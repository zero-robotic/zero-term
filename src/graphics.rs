//! Kitty static graphics: ordered protocol state and asynchronous bounded decode.
//! Protocol: https://sw.kovidgoyal.net/kitty/graphics-protocol/
use crate::terminal::Proxy;
use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    graphics::{GraphicsContext, GraphicsCursor, GraphicsEvent, GraphicsObserver},
    vte::ansi::ClearMode,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Cursor, Read},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, OnceLock, Weak,
    },
    thread,
};
use zui_paint::{ImageLimits, ImageResource, ImageSampling, Painter, Path};
use zui_types::{Affine, Extent, Point, Rect};

const MAX_IMAGE: usize = 64 * 1024 * 1024;
const MAX_TOTAL: usize = 128 * 1024 * 1024;
const MAX_PLACEMENTS: usize = 4096;
const MAX_IMAGES: usize = 128;
const MAX_DIMENSION: u32 = 8192;
type Params = BTreeMap<u8, i64>;
fn number(p: &Params, key: u8, default: i64) -> i64 {
    p.get(&key).copied().unwrap_or(default)
}
fn positive(p: &Params, key: u8) -> u32 {
    number(p, key, 0).max(0).min(u32::MAX as i64) as u32
}
fn parse(data: &[u8]) -> Result<(Params, &[u8]), &'static str> {
    let split = data.iter().position(|b| *b == b';').unwrap_or(data.len());
    let mut params = Params::new();
    for part in data[..split]
        .split(|b| *b == b',')
        .filter(|p| !p.is_empty())
    {
        if part.len() < 3 || part[1] != b'=' {
            return Err("EINVAL:invalid control fields");
        }
        let key = part[0];
        let value = if b"atode".contains(&key) && part.len() == 3 && part[2].is_ascii_alphabetic() {
            i64::from(part[2])
        } else {
            std::str::from_utf8(&part[2..])
                .ok()
                .and_then(|v| v.parse().ok())
                .ok_or("EINVAL:invalid number")?
        };
        if params.insert(key, value).is_some() {
            return Err("EINVAL:duplicate key");
        }
    }
    Ok((params, data.get(split + 1..).unwrap_or_default()))
}
#[derive(Clone)]
struct Placement {
    image: u32,
    id: u32,
    row: i32,
    col: usize,
    alternate: bool,
    clip_rows: Option<(f64, f64)>,
    params: Params, // Logical placement keeps explicit cell sizing across font/DPI changes.
}
struct Image {
    extent: Extent,
    generation: u64,
    reserved: usize,
    resource: Option<ImageResource>,
}
struct Transfer {
    params: Params,
    bytes: Vec<u8>,
}
struct State {
    images: HashMap<u32, Image>,
    placements: Vec<Placement>,
    transfer: Option<Transfer>,
    numbers: HashMap<u32, u32>,
    next_id: u32,
    generation: u64,
    cell: (f64, f64),
    alternate: bool,
}
struct Job {
    id: u32,
    generation: u64,
    params: Params,
    bytes: Vec<u8>,
    extent: Extent,
    query: bool,
}
pub struct Graphics {
    active: AtomicBool,
    state: Mutex<State>,
    worker: OnceLock<mpsc::SyncSender<Job>>,
    owner: Weak<Graphics>,
    proxy: Proxy,
}
#[derive(Clone)]
pub struct DrawImage {
    pub resource: ImageResource,
    pub source: Rect,
    pub target: Rect,
    pub z: i32,
    image_id: u32,
}
impl DrawImage {
    pub fn paint(&self, painter: &mut Painter<'_>, origin: Point) {
        let target = Rect::new(
            origin.x + self.target.origin.x,
            origin.y + self.target.origin.y,
            self.target.size.width,
            self.target.size.height,
        );
        let sx = target.size.width / self.source.size.width;
        let sy = target.size.height / self.source.size.height;
        painter.with_clip(Path::rectangle(target), |p| {
            p.with_transform(
                Affine([
                    sx,
                    0.0,
                    0.0,
                    sy,
                    target.origin.x - self.source.origin.x * sx,
                    target.origin.y - self.source.origin.y * sy,
                ]),
                |p| {
                    p.image(self.resource.clone(), ImageSampling::Bilinear);
                },
            );
        });
    }
}
impl Graphics {
    pub fn new(proxy: Proxy, size: WindowSize) -> Arc<Self> {
        Arc::new_cyclic(|owner| Self {
            active: AtomicBool::new(false),
            state: Mutex::new(State {
                images: HashMap::new(),
                placements: Vec::new(),
                transfer: None,
                numbers: HashMap::new(),
                next_id: 1,
                generation: 0,
                cell: (
                    f64::from(size.cell_width.max(1)),
                    f64::from(size.cell_height.max(1)),
                ),
                alternate: false,
            }),
            worker: OnceLock::new(),
            owner: owner.clone(),
            proxy,
        })
    }
    fn worker(&self) -> &mpsc::SyncSender<Job> {
        self.worker.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(4);
            let weak = self.owner.clone();
            thread::Builder::new()
                .name("kitty decode".into())
                .spawn(move || {
                    while let Ok(mut job) = rx.recv() {
                        let result = decode(&mut job);
                        let Some(graphics) = Weak::upgrade(&weak) else {
                            break;
                        };
                        let mut state = graphics.state.lock().unwrap();
                        if !job.query
                            && !state
                                .images
                                .get(&job.id)
                                .is_some_and(|i| i.generation == job.generation)
                        {
                            continue;
                        }
                        match result {
                            Ok(resource) => {
                                if !job.query {
                                    state.images.get_mut(&job.id).unwrap().resource =
                                        Some(resource);
                                }
                                graphics.reply(&job.params, "OK");
                            }
                            Err(error) => {
                                if !job.query {
                                    state.images.remove(&job.id);
                                    state.placements.retain(|p| p.image != job.id);
                                    state.numbers.retain(|_, id| *id != job.id);
                                }
                                graphics.reply(&job.params, error);
                            }
                        }
                        drop(state);
                        graphics.proxy.send_event(Event::Wakeup);
                    }
                })
                .expect("start image decoder");
            tx
        })
    }
    pub fn resize(&self, size: WindowSize) {
        self.state.lock().unwrap().cell = (
            f64::from(size.cell_width.max(1)),
            f64::from(size.cell_height.max(1)),
        );
    }
    fn reply(&self, p: &Params, result: &str) {
        let quiet = number(p, b'q', 0);
        if quiet == 2 || quiet == 1 && result == "OK" {
            return;
        }
        let id = positive(p, b'i');
        let num = positive(p, b'I');
        if id == 0 && num == 0 && number(p, b'a', b't' as i64) != b'q' as i64 {
            return;
        }
        let mut fields = format!("i={id}");
        if num != 0 {
            fields += &format!(",I={num}");
        }
        if p.contains_key(&b'p') {
            fields += &format!(",p={}", positive(p, b'p'));
        }
        self.proxy
            .send_event(Event::PtyWrite(format!("\x1b_G{fields};{result}\x1b\\")));
    }
    fn execute(
        &self,
        s: &mut State,
        p: Params,
        payload: &[u8],
        ctx: GraphicsContext,
    ) -> Result<GraphicsCursor, &'static str> {
        s.alternate = ctx.alternate;
        if positive(&p, b'i') != 0 && positive(&p, b'I') != 0 {
            return Err("EINVAL:image id and number are mutually exclusive");
        }
        let action = number(&p, b'a', b't' as i64) as u8;
        if action == b'd' {
            s.transfer = None;
            self.delete(s, &p, ctx)?;
            self.active.store(!s.images.is_empty(), Ordering::Relaxed);
            return Ok(GraphicsCursor::default());
        }
        if action == b'p' {
            let id = resolve_id(s, &p).ok_or("ENOENT:image not found")?;
            let movement = place(s, id, p.clone(), ctx)?;
            let mut response = p;
            response.insert(b'i', i64::from(id));
            self.reply(&response, "OK");
            return Ok(movement);
        }
        if !matches!(action, b't' | b'T' | b'q') {
            return Err("ENOTSUP:action not implemented");
        }
        if p.contains_key(&b'e') || positive(&p, b'U') != 0 || positive(&p, b'P') != 0 {
            return Err("ENOTSUP:extended placement not implemented");
        }
        if number(&p, b't', b'd' as i64) != b'd' as i64 {
            return Err("ENOTSUP:only direct data transmission supported");
        }
        // Chunk payloads are bounded by the parser; transfer memory has its own bound.
        let chunk = STANDARD
            .decode(payload)
            .map_err(|_| "EINVAL:invalid base64")?;
        let mut transfer = if let Some(transfer) = s.transfer.take() {
            // Continuations may only carry m/q; accepting changed metadata silently
            // could reinterpret a partially decoded image.
            if p.keys().any(|k| !b"mq".contains(k)) {
                return Err("EINVAL:interleaved transfer");
            }
            transfer
        } else {
            Transfer {
                params: p.clone(),
                bytes: Vec::new(),
            }
        };
        if transfer.bytes.len() + chunk.len() > MAX_IMAGE {
            return Err("E2BIG:transfer limit exceeded");
        }
        transfer.bytes.extend_from_slice(&chunk);
        if positive(&p, b'm') == 1 {
            s.transfer = Some(transfer);
            self.active.store(true, Ordering::Relaxed);
            return Ok(GraphicsCursor::default());
        }
        let mut p = transfer.params;
        let query = number(&p, b'a', b't' as i64) == b'q' as i64;
        let format = number(&p, b'f', 32);
        if !matches!(format, 24 | 32 | 100) {
            return Err("ENOTSUP:unsupported pixel format");
        }
        let extent = if format == 100 {
            if transfer.bytes.len() < 24 || !transfer.bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err("EINVAL:invalid PNG header");
            }
            Extent::new(
                u32::from_be_bytes(transfer.bytes[16..20].try_into().unwrap()),
                u32::from_be_bytes(transfer.bytes[20..24].try_into().unwrap()),
            )
        } else {
            Extent::new(positive(&p, b's'), positive(&p, b'v'))
        };
        let reserved = checked_size(extent)?;
        if number(&p, b'o', 0) == 0
            && format != 100
            && transfer.bytes.len() != reserved / 4 * (format as usize / 8)
        {
            return Err("EINVAL:pixel byte count mismatch");
        }
        if format == 100 && number(&p, b'o', 0) != 0 {
            return Err("ENOTSUP:PNG outer compression");
        }
        if number(&p, b'a', b't' as i64) == b'T' as i64 {
            if s.placements.len() >= MAX_PLACEMENTS {
                return Err("ENOSPC:placement budget exceeded");
            }
            validate_placement(&p, s.cell)?;
        }
        let mut id = positive(&p, b'i');
        let num = positive(&p, b'I');
        if id != 0 && num != 0 {
            return Err("EINVAL:image ID and number are mutually exclusive");
        }
        if id == 0 {
            while s.next_id == 0 || s.images.contains_key(&s.next_id) {
                s.next_id = s.next_id.wrapping_add(1);
            }
            id = s.next_id;
            s.next_id = s.next_id.wrapping_add(1);
            if num != 0 {
                p.insert(b'i', i64::from(id));
            }
        }
        if !query {
            let mut used: usize = s
                .images
                .iter()
                .filter(|(key, _)| **key != id)
                .map(|(_, i)| i.reserved)
                .sum();
            let mut unused: Vec<_> = s
                .images
                .iter()
                .filter(|(key, _)| **key != id && !s.placements.iter().any(|p| p.image == **key))
                .map(|(key, image)| (image.generation, *key))
                .collect();
            unused.sort_unstable();
            for (_, key) in unused {
                if used + reserved <= MAX_TOTAL
                    && (s.images.len() < MAX_IMAGES || s.images.contains_key(&id))
                {
                    break;
                }
                used -= s.images.remove(&key).unwrap().reserved;
            }
            s.numbers.retain(|_, id| s.images.contains_key(id));
            if used + reserved > MAX_TOTAL
                || s.images.len() >= MAX_IMAGES && !s.images.contains_key(&id)
            {
                return Err("ENOSPC:image cache budget exceeded");
            }
        }
        s.generation = s.generation.wrapping_add(1);
        let generation = s.generation;
        let job = Job {
            id,
            generation,
            params: p.clone(),
            bytes: transfer.bytes,
            extent,
            query,
        };
        // Queue never blocks the PTY or UI. Reservations include pending decode.
        if self.worker().try_send(job).is_err() {
            return Err("EBUSY:image decoder queue full");
        }
        let mut movement = GraphicsCursor::default();
        if !query {
            s.placements.retain(|place| place.image != id);
            self.active.store(true, Ordering::Relaxed);
            s.images.insert(
                id,
                Image {
                    extent,
                    generation,
                    reserved,
                    resource: None,
                },
            );
            if num != 0 {
                s.numbers.insert(num, id);
            }
            if number(&p, b'a', b't' as i64) == b'T' as i64 {
                movement = place(s, id, p, ctx)?;
            }
        }
        Ok(movement)
    }
    fn delete(&self, s: &mut State, p: &Params, ctx: GraphicsContext) -> Result<(), &'static str> {
        let what = number(p, b'd', b'a' as i64) as u8;
        let id = resolve_id(s, p);
        let placement = positive(p, b'p');
        if !b"aicnxyzpqr".contains(&what.to_ascii_lowercase()) {
            return Err("ENOTSUP:deletion selector not implemented");
        }
        let mut freed = Vec::new();
        s.placements.retain(|v| {
            if v.alternate != ctx.alternate {
                return true;
            }
            let (width, height) = s
                .images
                .get(&v.image)
                .map(|image| {
                    let (_, w, h) = geometry(image.extent, &v.params, s.cell);
                    (w, h)
                })
                .unwrap_or((0.0, 0.0));
            let left = v.col as f64 * s.cell.0 + number(&v.params, b'X', 0) as f64;
            let top = v.row as f64 * s.cell.1 + number(&v.params, b'Y', 0) as f64;
            let intersects_col = |col: usize| {
                left < (col + 1) as f64 * s.cell.0 && left + width > col as f64 * s.cell.0
            };
            let intersects_row = |row: i32| {
                top < (row as f64 + 1.0) * s.cell.1 && top + height > row as f64 * s.cell.1
            };
            let hit = match what.to_ascii_lowercase() {
                b'a' => {
                    v.row >= 0
                        || v.row + placement_rows(s.images.get(&v.image), v, s.cell) as i32 > 0
                }
                b'i' | b'n' => Some(v.image) == id && (placement == 0 || placement == v.id),
                b'c' => intersects_row(ctx.cursor.line.0) && intersects_col(ctx.cursor.column.0),
                b'x' => intersects_col(positive(p, b'x').saturating_sub(1) as usize),
                b'y' => intersects_row(positive(p, b'y').saturating_sub(1) as i32),
                b'p' | b'q' => {
                    intersects_col(positive(p, b'x').saturating_sub(1) as usize)
                        && intersects_row(positive(p, b'y').saturating_sub(1) as i32)
                        && (!what.eq_ignore_ascii_case(&b'q')
                            || number(&v.params, b'z', 0) == number(p, b'z', 0))
                }
                b'r' => v.image >= positive(p, b'x') && v.image <= positive(p, b'y'),
                b'z' => number(&v.params, b'z', 0) == number(p, b'z', 0),
                _ => false,
            };
            if hit {
                freed.push(v.image);
            }
            !hit
        });
        if what.is_ascii_uppercase() {
            if matches!(what, b'I' | b'N') {
                if let Some(id) = id {
                    freed.push(id);
                }
            }
            if what == b'R' {
                freed.extend(
                    s.images
                        .keys()
                        .copied()
                        .filter(|id| *id >= positive(p, b'x') && *id <= positive(p, b'y')),
                );
            }
            for id in freed {
                if !s.placements.iter().any(|v| v.image == id) {
                    s.images.remove(&id);
                }
            }
            s.numbers.retain(|_, id| s.images.contains_key(id));
        }
        Ok(())
    }
    pub fn snapshot(
        &self,
        offset: usize,
        alternate: bool,
        cell: (f64, f64),
        viewport: Rect,
    ) -> Vec<DrawImage> {
        if !self.active.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let s = self.state.lock().unwrap();
        let mut out = Vec::new();
        for p in &s.placements {
            if p.alternate != alternate {
                continue;
            }
            let Some(image) = s.images.get(&p.image) else {
                continue;
            };
            let Some(resource) = &image.resource else {
                continue;
            };
            let (mut source, width, height) = geometry(image.extent, &p.params, s.cell);
            let (pad_x, pad_y) = letterbox(&p.params, s.cell, width, height);
            let mut target = Rect::new(
                p.col as f64 * cell.0
                    + (number(&p.params, b'X', 0) as f64 + pad_x) * cell.0 / s.cell.0,
                (p.row as f64 + offset as f64) * cell.1
                    + (number(&p.params, b'Y', 0) as f64 + pad_y) * cell.1 / s.cell.1,
                width * cell.0 / s.cell.0,
                height * cell.1 / s.cell.1,
            );
            if let Some((top, bottom)) = p.clip_rows {
                let y1 = target
                    .origin
                    .y
                    .max((p.row as f64 + offset as f64 + top) * cell.1);
                let y2 = (target.origin.y + target.size.height)
                    .min((p.row as f64 + offset as f64 + bottom) * cell.1);
                if y2 <= y1 {
                    continue;
                }
                let scale = source.size.height / target.size.height;
                source.origin.y += (y1 - target.origin.y) * scale;
                source.size.height = (y2 - y1) * scale;
                target.origin.y = y1;
                target.size.height = y2 - y1;
            }
            if target.origin.y + target.size.height <= 0.0
                || target.origin.y >= viewport.size.height
                || target.origin.x >= viewport.size.width
            {
                continue;
            }
            out.push(DrawImage {
                resource: resource.clone(),
                image_id: p.image,
                source,
                target,
                z: number(&p.params, b'z', 0).clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            });
        }
        out.sort_by_key(|i| (i.z, i.image_id));
        out
    }
    #[cfg(test)]
    pub fn resident_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .images
            .values()
            .map(|i| i.reserved)
            .sum()
    }
}
impl GraphicsObserver for Graphics {
    fn command(&self, data: &[u8], ctx: GraphicsContext) -> GraphicsCursor {
        let Ok((params, payload)) = parse(data) else {
            return GraphicsCursor::default();
        };
        let mut s = self.state.lock().unwrap();
        let reply_params = s
            .transfer
            .as_ref()
            .map(|t| t.params.clone())
            .unwrap_or_else(|| params.clone());
        match self.execute(&mut s, params.clone(), payload, ctx) {
            Ok(movement) => movement,
            Err(error) => {
                s.transfer = None;
                self.reply(&reply_params, error);
                GraphicsCursor::default()
            }
        }
    }
    fn event(&self, event: GraphicsEvent) {
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        let mut s = self.state.lock().unwrap();
        let alternate = s.alternate;
        match event {
            GraphicsEvent::Scroll {
                region,
                delta,
                history_limit,
                screen_lines,
            } => {
                let cell = s.cell;
                let State {
                    placements, images, ..
                } = &mut *s;
                placements.retain_mut(|p| {
                    if p.alternate != alternate {
                        return true;
                    }
                    let history_scroll = region.start.0 == 0
                        && region.end.0 == screen_lines as i32
                        && delta < 0
                        && !alternate;
                    let Some(image) = images.get(&p.image) else {
                        return false;
                    };
                    let (_, width, height) = geometry(image.extent, &p.params, cell);
                    let (_, pad_y) = letterbox(&p.params, cell, width, height);
                    let top = (number(&p.params, b'Y', 0) as f64 + pad_y) / cell.1;
                    let bottom = top + height / cell.1;
                    let (top, bottom) = p
                        .clip_rows
                        .map(|(a, b)| (top.max(a), bottom.min(b)))
                        .unwrap_or((top, bottom));
                    if history_scroll {
                        p.row = p.row.saturating_add(delta);
                        p.row as f64 + bottom > -(history_limit as f64)
                    } else {
                        // Only images entirely inside the scroll region participate.
                        if p.row as f64 + top < region.start.0 as f64
                            || p.row as f64 + bottom > region.end.0 as f64
                        {
                            return true;
                        }
                        p.row = p.row.saturating_add(delta);
                        let top = top.max(region.start.0 as f64 - p.row as f64);
                        let bottom = bottom.min(region.end.0 as f64 - p.row as f64);
                        p.clip_rows = Some((top, bottom));
                        bottom > top
                    }
                });
            }
            GraphicsEvent::Clear { mode, cursor: _ } => {
                s.placements.retain(|p| {
                    p.alternate != alternate
                        || match mode {
                            ClearMode::All => false,
                            ClearMode::Saved => p.row >= 0,
                            ClearMode::Above | ClearMode::Below => true,
                        }
                });
            }
            GraphicsEvent::Alternate(active) => {
                s.alternate = active;
                if active {
                    s.placements.retain(|p| !p.alternate);
                }
            }
            GraphicsEvent::Reset => {
                self.active.store(false, Ordering::Relaxed);
                s.images.clear();
                s.placements.clear();
                s.numbers.clear();
                s.transfer = None;
                s.alternate = false;
            }
            GraphicsEvent::Resize { delta, .. } => {
                for p in &mut s.placements {
                    if p.alternate == alternate {
                        p.row = p.row.saturating_add(delta);
                    }
                }
            }
        }
    }
}
fn resolve_id(s: &State, p: &Params) -> Option<u32> {
    let id = positive(p, b'i');
    if id != 0 {
        Some(id)
    } else {
        s.numbers.get(&positive(p, b'I')).copied()
    }
}
fn checked_size(extent: Extent) -> Result<usize, &'static str> {
    let bytes = extent.width as u64 * extent.height as u64 * 4;
    if extent.width == 0
        || extent.height == 0
        || extent.width > MAX_DIMENSION
        || extent.height > MAX_DIMENSION
        || bytes > MAX_IMAGE as u64
    {
        Err("E2BIG:invalid image dimensions")
    } else {
        Ok(bytes as usize)
    }
}
fn geometry(extent: Extent, p: &Params, cell: (f64, f64)) -> (Rect, f64, f64) {
    let x = f64::from(positive(p, b'x').min(extent.width.saturating_sub(1)));
    let y = f64::from(positive(p, b'y').min(extent.height.saturating_sub(1)));
    let width = f64::from(positive(p, b'w').max(1));
    let height = f64::from(positive(p, b'h').max(1));
    let source = Rect::new(
        x,
        y,
        if p.contains_key(&b'w') {
            width.min(f64::from(extent.width) - x)
        } else {
            f64::from(extent.width) - x
        },
        if p.contains_key(&b'h') {
            height.min(f64::from(extent.height) - y)
        } else {
            f64::from(extent.height) - y
        },
    );
    let rows = positive(p, b'r');
    let cols = positive(p, b'c');
    let (mut w, mut h) = (source.size.width, source.size.height);
    if rows != 0 || cols != 0 {
        let scale = match (cols, rows) {
            (0, r) => f64::from(r) * cell.1 / h,
            (c, 0) => f64::from(c) * cell.0 / w,
            (c, r) => (f64::from(c) * cell.0 / w).min(f64::from(r) * cell.1 / h),
        };
        w *= scale;
        h *= scale;
    }
    (source, w, h)
}
fn letterbox(p: &Params, cell: (f64, f64), width: f64, height: f64) -> (f64, f64) {
    if positive(p, b'c') != 0 && positive(p, b'r') != 0 {
        (
            (f64::from(positive(p, b'c')) * cell.0 - width).max(0.0) / 2.0,
            (f64::from(positive(p, b'r')) * cell.1 - height).max(0.0) / 2.0,
        )
    } else {
        (0.0, 0.0)
    }
}
fn placement_rows(image: Option<&Image>, p: &Placement, cell: (f64, f64)) -> usize {
    image
        .map(|i| (geometry(i.extent, &p.params, cell).2 / cell.1).ceil() as usize)
        .unwrap_or(1)
}
fn validate_placement(p: &Params, cell: (f64, f64)) -> Result<(), &'static str> {
    if number(p, b'X', 0) < 0
        || number(p, b'Y', 0) < 0
        || number(p, b'X', 0) as f64 >= cell.0
        || number(p, b'Y', 0) as f64 >= cell.1
    {
        return Err("EINVAL:invalid cell offset");
    }
    Ok(())
}
fn place(
    s: &mut State,
    id: u32,
    p: Params,
    ctx: GraphicsContext,
) -> Result<GraphicsCursor, &'static str> {
    if positive(&p, b'U') != 0 || positive(&p, b'P') != 0 {
        return Err("ENOTSUP:extended placement not implemented");
    }
    let image = s.images.get(&id).ok_or("ENOENT:image not found")?;
    let placement = positive(&p, b'p');
    let replacing = placement != 0
        && s.placements
            .iter()
            .any(|v| v.image == id && v.id == placement && v.alternate == ctx.alternate);
    if s.placements.len() >= MAX_PLACEMENTS && !replacing {
        return Err("ENOSPC:placement budget exceeded");
    }
    let (_, w, h) = geometry(image.extent, &p, s.cell);
    validate_placement(&p, s.cell)?;
    let movement = if positive(&p, b'C') == 1 {
        GraphicsCursor::default()
    } else {
        GraphicsCursor {
            rows: positive(&p, b'r').max((h / s.cell.1).ceil() as u32) as usize,
            columns: positive(&p, b'c').max((w / s.cell.0).ceil() as u32) as usize,
        }
    };
    let placement = positive(&p, b'p');
    if placement != 0 {
        s.placements
            .retain(|v| !(v.image == id && v.id == placement && v.alternate == ctx.alternate));
    }
    s.placements.push(Placement {
        image: id,
        id: placement,
        row: ctx.cursor.line.0,
        col: ctx.cursor.column.0,
        alternate: ctx.alternate,
        clip_rows: None,
        params: p,
    });
    Ok(movement)
}
fn decode(job: &mut Job) -> Result<ImageResource, &'static str> {
    let mut bytes = std::mem::take(&mut job.bytes);
    let compression = number(&job.params, b'o', 0);
    if compression != 0 {
        if compression != b'z' as i64 {
            return Err("ENOTSUP:compression not supported");
        }
        let mut decoded = Vec::new();
        flate2::read::ZlibDecoder::new(bytes.as_slice())
            .take((MAX_IMAGE + 1) as u64)
            .read_to_end(&mut decoded)
            .map_err(|_| "EINVAL:invalid zlib stream")?;
        if decoded.len() > MAX_IMAGE {
            return Err("E2BIG:decompressed image too large");
        }
        bytes = decoded;
    }
    let rgba = match number(&job.params, b'f', 32) {
        100 => {
            let mut decoder = png::Decoder::new(Cursor::new(bytes));
            decoder.set_limits(png::Limits { bytes: MAX_IMAGE });
            decoder
                .set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut reader = decoder.read_info().map_err(|_| "EINVAL:invalid PNG")?;
            let length = reader
                .output_buffer_size()
                .filter(|n| *n <= MAX_IMAGE)
                .ok_or("E2BIG:PNG buffer too large")?;
            let mut buffer = vec![0; length];
            let info = reader
                .next_frame(&mut buffer)
                .map_err(|_| "EINVAL:invalid PNG pixels")?;
            if Extent::new(info.width, info.height) != job.extent {
                return Err("EINVAL:PNG dimensions changed");
            }
            buffer.truncate(info.buffer_size());
            match info.color_type {
                png::ColorType::Rgba => buffer,
                png::ColorType::Rgb => buffer
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect(),
                png::ColorType::Grayscale => {
                    buffer.iter().flat_map(|v| [*v, *v, *v, 255]).collect()
                }
                png::ColorType::GrayscaleAlpha => buffer
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[0], p[0], p[1]])
                    .collect(),
                _ => return Err("ENOTSUP:PNG color format"),
            }
        }
        24 => {
            if bytes.len() != job.extent.width as usize * job.extent.height as usize * 3 {
                return Err("EINVAL:RGB byte count mismatch");
            }
            bytes
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect()
        }
        32 => bytes,
        _ => return Err("ENOTSUP:pixel format"),
    };
    ImageResource::from_rgba8(
        job.extent,
        rgba,
        ImageLimits {
            max_dimension: MAX_DIMENSION,
            max_bytes: MAX_IMAGE,
        },
    )
    .map_err(|_| "EINVAL:invalid image pixels")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        index::{Column, Line},
        term::{test::TermSize, Config},
        vte::ansi::Processor,
        Term,
    };
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };
    fn setup() -> (Arc<Graphics>, Term<Proxy>, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let proxy = Proxy::new(tx, Arc::new(AtomicBool::new(false)));
        let size = WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: 10,
            cell_height: 20,
        };
        let graphics = Graphics::new(proxy.clone(), size);
        let mut term = Term::new(Config::default(), &TermSize::new(80, 24), proxy);
        term.set_graphics(graphics.clone());
        (graphics, term, rx)
    }
    fn packet(params: &str, data: &[u8]) -> Vec<u8> {
        format!("\x1b_G{params};{}\x1b\\", STANDARD.encode(data)).into_bytes()
    }
    fn wait_reply(rx: &mpsc::Receiver<Event>, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("graphics response timeout");
            if let Event::PtyWrite(reply) = event {
                assert!(reply.contains(needle), "{reply}");
                return;
            }
        }
    }
    fn visible(g: &Graphics, alternate: bool, offset: usize) -> Vec<DrawImage> {
        g.snapshot(
            offset,
            alternate,
            (10.0, 20.0),
            Rect::new(0.0, 0.0, 800.0, 480.0),
        )
    }
    #[test]
    fn fragmented_transfer_placement_reuse_delete_and_cursor() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        let bytes = packet(
            "a=T,f=32,s=2,v=1,i=41,r=2",
            &[255, 0, 0, 255, 0, 255, 0, 255],
        );
        for byte in bytes {
            parser.advance(&mut term, &[byte]);
        }
        wait_reply(&rx, "i=41;OK");
        assert_eq!(term.grid().cursor.point.line.0, 2);
        assert_eq!(term.grid().cursor.point.column.0, 8);
        let first = visible(&g, false, 0);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].target.size.height, 40.0);
        parser.advance(&mut term, b"\x1b_Ga=p,i=41,p=2,r=3,C=1;\x1b\\");
        wait_reply(&rx, "OK");
        let second = visible(&g, false, 0);
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].resource.id(), second[1].resource.id());
        assert_eq!(second[1].target.size.height, 60.0);
        parser.advance(&mut term, b"\x1b_Ga=d,d=I,i=41;\x1b\\");
        assert!(visible(&g, false, 0).is_empty());
        assert_eq!(g.resident_bytes(), 0);
    }
    #[test]
    fn png_chunks_query_invalid_data_and_cancel_do_not_leak_text() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[255; 16])
                .unwrap();
        }
        parser.advance(&mut term, &packet("a=T,f=100,i=5,C=1,m=1", &png[..24]));
        parser.advance(&mut term, &packet("m=0", &png[24..]));
        wait_reply(&rx, "OK");
        assert_eq!(visible(&g, false, 0).len(), 1);
        parser.advance(&mut term, &packet("a=q,f=32,s=1,v=1,i=91", &[1, 2, 3, 255]));
        wait_reply(&rx, "i=91;OK");
        assert_eq!(g.state.lock().unwrap().images.len(), 1);
        parser.advance(&mut term, &packet("a=T,f=32,s=2,v=2,i=92", &[1, 2, 3, 255]));
        wait_reply(&rx, "EINVAL");
        assert_eq!(g.state.lock().unwrap().images.len(), 1);
        parser.advance(&mut term, b"\x1b_Ga=T,f=32,s=1,v=1;XXXX\x18abc");
        assert_eq!(
            term.grid()[alacritty_terminal::index::Point::new(Line(0), Column(0))].c,
            'a'
        );
        let oversized = format!("\x1b_G{}\x1b\\Z", "x".repeat(20000));
        parser.advance(&mut term, oversized.as_bytes());
        assert_eq!(
            term.grid()[alacritty_terminal::index::Point::new(Line(0), Column(3))].c,
            'Z'
        );
    }
    #[test]
    fn scroll_alternate_reset_and_size_changes_follow_grid() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b[24;1H");
        parser.advance(
            &mut term,
            &packet("a=T,f=32,s=1,v=1,i=7,r=1,C=1", &[255; 4]),
        );
        wait_reply(&rx, "OK");
        assert_eq!(visible(&g, false, 0)[0].target.origin.y, 460.0);
        parser.advance(&mut term, b"\r\n");
        assert_eq!(visible(&g, false, 0)[0].target.origin.y, 440.0);
        parser.advance(&mut term, b"\x1b[?1049h");
        assert!(visible(&g, true, 0).is_empty());
        parser.advance(&mut term, b"\x1b[?1049l");
        assert_eq!(visible(&g, false, 0).len(), 1);
        g.resize(WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: 20,
            cell_height: 40,
        });
        let resized = g.snapshot(0, false, (20.0, 40.0), Rect::new(0.0, 0.0, 1600.0, 960.0));
        assert_eq!(resized[0].target.size.height, 40.0);
        parser.advance(&mut term, b"\x1b[2J");
        assert!(visible(&g, false, 0).is_empty());
        parser.advance(&mut term, b"\x1bc");
        assert_eq!(g.resident_bytes(), 0);
    }
    #[test]
    fn deletion_intersects_image_interior_and_reset_aborts_transfer() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        for selector in [
            "d=c",
            "d=x,x=3",
            "d=y,y=2",
            "d=p,x=3,y=2",
            "d=q,x=3,y=2,z=0",
            "d=r,x=6,y=8",
        ] {
            parser.advance(&mut term, b"\x1b[H");
            parser.advance(
                &mut term,
                &packet("a=T,f=32,s=1,v=1,i=7,r=3,C=1", &[255; 4]),
            );
            wait_reply(&rx, "OK");
            assert_eq!(visible(&g, false, 0).len(), 1);
            parser.advance(&mut term, b"\x1b[2;3H");
            parser.advance(&mut term, format!("\x1b_Ga=d,{selector};\x1b\\").as_bytes());
            assert!(visible(&g, false, 0).is_empty(), "{selector}");
        }
        parser.advance(&mut term, b"\x1b_Ga=d,d=I,i=7;\x1b\\");
        parser.advance(&mut term, &packet("a=T,f=32,s=1,v=1,i=9,m=1", &[255; 3]));
        parser.advance(&mut term, b"\x1bc");
        assert!(g.state.lock().unwrap().transfer.is_none());
        assert_eq!(g.resident_bytes(), 0);
    }
    #[test]
    fn letterbox_z_order_and_unused_cache_eviction() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        for id in [9, 3] {
            parser.advance(
                &mut term,
                &packet(&format!("a=T,f=32,s=1,v=1,i={id},c=8,r=2,C=1"), &[255; 4]),
            );
            wait_reply(&rx, "OK");
        }
        let images = visible(&g, false, 0);
        assert_eq!(
            images.iter().map(|i| i.image_id).collect::<Vec<_>>(),
            vec![3, 9]
        );
        assert_eq!(images[0].target, Rect::new(20.0, 0.0, 40.0, 40.0));
        parser.advance(&mut term, b"\x1bc");
        for id in 1..=129 {
            parser.advance(
                &mut term,
                &packet(&format!("a=t,f=32,s=1,v=1,i={id}"), &[255; 4]),
            );
            wait_reply(&rx, "OK");
        }
        {
            let state = g.state.lock().unwrap();
            assert_eq!(state.images.len(), MAX_IMAGES);
            assert!(!state.images.contains_key(&1));
            assert!(state.images.contains_key(&129));
        }
        parser.advance(&mut term, b"\x1b_Ga=d,d=R,x=1,y=129;\x1b\\");
        assert_eq!(g.resident_bytes(), 0);
    }
    #[test]
    fn margin_scroll_clips_images_and_text_erasure_keeps_them() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b[3;1H");
        parser.advance(
            &mut term,
            &packet("a=T,f=32,s=1,v=1,i=7,r=3,C=1", &[255; 4]),
        );
        wait_reply(&rx, "OK");
        parser.advance(&mut term, b"\x1b[3;5r\x1b[S");
        let images = visible(&g, false, 0);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].target.origin.y, 40.0);
        assert_eq!(images[0].target.size.height, 40.0);
        assert!((images[0].source.origin.y - 1.0 / 3.0).abs() < 1e-6);
        parser.advance(&mut term, b"\x1b[J");
        assert_eq!(visible(&g, false, 0).len(), 1);
        parser.advance(&mut term, b"\x1b[2J");
        assert!(visible(&g, false, 0).is_empty());
    }
    #[test]
    fn compressed_rgb_number_lookup_and_dpi_sizing() {
        use std::io::Write;
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&[255, 0, 0, 0, 255, 0]).unwrap();
        parser.advance(
            &mut term,
            &packet(
                "a=T,f=24,s=2,v=1,I=99,o=z,r=2,C=1",
                &encoder.finish().unwrap(),
            ),
        );
        wait_reply(&rx, "I=99;OK");
        assert_eq!(visible(&g, false, 0)[0].target.size.height, 40.0);
        g.resize(WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: 20,
            cell_height: 40,
        });
        assert_eq!(visible(&g, false, 0)[0].target.size.height, 40.0);
        let id = *g.state.lock().unwrap().numbers.get(&99).unwrap();
        parser.advance(&mut term, b"\x1b_Ga=p,I=99,p=2,r=1,C=1;\x1b\\");
        wait_reply(&rx, &format!("i={id},I=99,p=2;OK"));
    }
    #[test]
    fn memory_limits_and_unsupported_transports_report_errors() {
        let (g, mut term, rx) = setup();
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, &packet("a=T,f=32,s=9000,v=9000,i=1", &[]));
        wait_reply(&rx, "E2BIG");
        assert_eq!(g.resident_bytes(), 0);
        parser.advance(&mut term, &packet("a=q,t=f,i=2", b"/etc/passwd"));
        wait_reply(&rx, "ENOTSUP");
        parser.advance(&mut term, b"\x1b_Ga=q,t=s,i=3;\x1b\\");
        wait_reply(&rx, "ENOTSUP");
    }
}
