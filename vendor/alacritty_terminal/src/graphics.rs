//! Optional graphics integration. No image decoding or renderer dependency here.
use std::ops::Range;
use crate::index::{Line, Point};
use crate::vte::ansi::ClearMode;

#[derive(Clone, Copy, Debug)]
pub struct GraphicsContext {
    pub cursor: Point,
    pub columns: usize,
    pub screen_lines: usize,
    pub alternate: bool,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct GraphicsCursor {
    pub rows: usize,
    pub columns: usize,
}
#[derive(Clone, Debug)]
pub enum GraphicsEvent {
    Scroll { region: Range<Line>, delta: i32, history_limit: usize, screen_lines: usize },
    Clear { mode: ClearMode, cursor: Point },
    Alternate(bool),
    Reset,
    Resize { columns: usize, lines: usize, delta: i32 },
}
/// Calls run in PTY byte order under the terminal lock. Implementations must not
/// decode images, wait for workers, or acquire the terminal lock recursively.
pub trait GraphicsObserver: Send + Sync {
    fn command(&self, command: &[u8], context: GraphicsContext) -> GraphicsCursor;
    fn event(&self, event: GraphicsEvent);
}
