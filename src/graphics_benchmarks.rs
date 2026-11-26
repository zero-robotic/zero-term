//! Image-specific release measurements and a real-PTY GPU visual fixture.
use super::*;
use alacritty_terminal::{tty::Shell, vte::ansi::Processor};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::time::Instant;
use zui_paint::{Frame, OffscreenRenderer, RenderLimits};
use zui_types::Extent;

fn png_data(width: u32, height: u32, noise: bool) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let mut seed = 12345_u32;
    for y in 0..height {
        for x in 0..width {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            if noise {
                pixels.extend_from_slice(&[seed as u8, (seed >> 8) as u8, (seed >> 16) as u8, 255]);
            } else {
                pixels.extend_from_slice(&[
                    (x * 255 / width) as u8,
                    (y * 255 / height) as u8,
                    if (x / 32 + y / 32) % 2 == 0 { 180 } else { 40 },
                    255,
                ]);
            }
        }
    }
    let mut result = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut result, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    result
}
fn packets(png: &[u8], fields: &str) -> Vec<u8> {
    let data = STANDARD.encode(png);
    let mut out = Vec::new();
    for (i, chunk) in data.as_bytes().chunks(4096).enumerate() {
        out.extend_from_slice(
            format!(
                "\x1b_G{}m={};",
                if i == 0 {
                    format!("a=T,t=d,f=100,i=42,q=2,{fields},")
                } else {
                    String::new()
                },
                usize::from((i + 1) * 4096 < data.len())
            )
            .as_bytes(),
        );
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}
fn visible(app: &TerminalApp) -> Vec<crate::graphics::DrawImage> {
    let term = app.tabs[0].term.lock();
    app.tabs[0].graphics.snapshot(
        term.grid().display_offset(),
        term.mode().contains(TermMode::ALT_SCREEN),
        (app.text.cell_width, app.text.cell_height),
        app.term_rect(),
    )
}
fn wait_image(app: &mut TerminalApp, deadline: Instant) {
    while visible(app).is_empty() {
        assert!(Instant::now() < deadline, "image decode timeout");
        app.tabs[0].poll();
        std::thread::sleep(Duration::from_micros(100));
    }
}
fn report(name: &str, mut samples: Vec<f64>) {
    samples.sort_by(f64::total_cmp);
    println!(
        "IMAGE_BENCH {name} n={} median_ms={:.6} p95_ms={:.6}",
        samples.len(),
        samples[samples.len() / 2],
        samples[(samples.len() * 95 / 100).min(samples.len() - 1)]
    );
}
#[test]
#[ignore = "release GPU image benchmark and visual artifact"]
fn graphics_performance_report() {
    assert!(
        !std::hint::black_box(cfg!(debug_assertions)),
        "use --release"
    );
    let mut app = TerminalApp::with_shell(
        None,
        Some(Shell::new(
            "/bin/sh".into(),
            vec!["-c".into(), "exit".into()],
        )),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !app.tabs[0].exited {
        assert!(Instant::now() < deadline);
        app.tabs[0].poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut gpu =
        pollster::block_on(zui_render_gpu::GpuRenderer::new(RenderLimits::default())).unwrap();
    let metrics = WindowMetrics {
        extent: Extent::new(2000, 1360),
        scale: 2.0,
        occluded: false,
    };
    app.scale = metrics.scale;
    let size = app.dimensions();
    app.tabs[0].resize(size);
    let mut parser: Processor = Processor::new();
    for (name, w, h, noise) in [
        ("png_1080p", 1920, 1080, false),
        ("png_4k_noise", 3840, 2160, true),
    ] {
        let data = png_data(w, h, noise);
        let packet = packets(&data, "p=1,r=20,C=1");
        println!(
            "IMAGE_SIZE {name} png_bytes={} wire_bytes={} rgba_bytes={}",
            data.len(),
            packet.len(),
            w as usize * h as usize * 4
        );
        let mut parse = Vec::new();
        let mut ready = Vec::new();
        let mut first_frame = Vec::new();
        for _ in 0..5 {
            {
                let mut term = app.tabs[0].term.lock();
                parser.advance(&mut *term, b"\x1b_Ga=d,d=A;\x1b\\\x1b[2J\x1b[H");
            }
            let start = Instant::now();
            // Match streaming input: never hold the terminal lock across decoding.
            for chunk in packet.chunks(16 * 1024) {
                parser.advance(&mut *app.tabs[0].term.lock(), chunk);
            }
            parse.push(start.elapsed().as_secs_f64() * 1000.0);
            wait_image(&mut app, start + Duration::from_secs(10));
            ready.push(start.elapsed().as_secs_f64() * 1000.0);
            let mut scene = Scene::new();
            app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
            std::hint::black_box(
                gpu.render(
                    &scene,
                    Frame {
                        extent: metrics.extent,
                        scale: 2.0,
                        background: BG,
                    },
                )
                .unwrap(),
            );
            first_frame.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        report(&format!("{name}_parse"), parse);
        report(&format!("{name}_ready"), ready);
        report(&format!("{name}_first_gpu_frame"), first_frame);
        let mut frames = Vec::new();
        let mut draws = Vec::new();
        let mut scene = Scene::new();
        for i in 0..120 {
            // Reposition a cached image: pixel resource identity must stay stable.
            let row = 1 + i % 2;
            let cmd = format!("\x1b[{row};1H\x1b_Ga=p,i=42,p=1,r=20,C=1,q=2;\x1b\\");
            parser.advance(&mut *app.tabs[0].term.lock(), cmd.as_bytes());
            let start = Instant::now();
            app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
            if i >= 20 {
                draws.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            let start = Instant::now();
            std::hint::black_box(
                gpu.render(
                    &scene,
                    Frame {
                        extent: metrics.extent,
                        scale: 2.0,
                        background: BG,
                    },
                )
                .unwrap(),
            );
            if i >= 20 {
                frames.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        report(&format!("{name}_cached_scene"), draws);
        report(&format!("{name}_cached_gpu_readback"), frames);
        println!(
            "IMAGE_RESIDENT {name} bytes={}",
            app.tabs[0].graphics.resident_bytes()
        );
    }
}
#[test]
#[ignore = "real PTY -> Kitty -> GPU visual verification"]
fn kitty_pty_visual() {
    let out = std::path::Path::new("target/kitty");
    std::fs::create_dir_all(out).unwrap();
    let data = png_data(640, 320, false);
    std::fs::write(out.join("demo.png"), &data).unwrap();
    let mut sequence = "\x1b[2J\x1b[HBefore image / 图片前\r\n".as_bytes().to_vec();
    sequence.extend(packets(&data, "r=10"));
    sequence.extend_from_slice(b"\r\nAfter image / text below\r\n");
    std::fs::write(out.join("sequence.bin"), &sequence).unwrap();
    let mut app = TerminalApp::with_shell(
        None,
        Some(Shell::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "sleep 0.1; cat target/kitty/sequence.bin".into(),
            ],
        )),
    )
    .unwrap();
    let metrics = WindowMetrics {
        extent: Extent::new(2000, 1360),
        scale: 2.0,
        occluded: false,
    };
    app.scale = 2.0;
    let size = app.dimensions();
    app.tabs[0].resize(size);
    wait_image(&mut app, Instant::now() + Duration::from_secs(5));
    let images = visible(&app);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].target.size.height, 10.0 * app.text.cell_height);
    let mut scene = Scene::new();
    app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
    scene.validate(RenderLimits::default()).unwrap();
    let mut gpu =
        pollster::block_on(zui_render_gpu::GpuRenderer::new(RenderLimits::default())).unwrap();
    let pixels = gpu
        .render(
            &scene,
            Frame {
                extent: metrics.extent,
                scale: 2.0,
                background: BG,
            },
        )
        .unwrap();
    let mut ppm = b"P6\n2000 1360\n255\n".to_vec();
    for rgba in pixels.pixels().as_chunks::<4>().0 {
        ppm.extend_from_slice(&rgba[..3]);
    }
    std::fs::write(out.join("pty-gpu.ppm"), ppm).unwrap();
}

#[test]
#[ignore = "real PTY input and UI lock latency during a large image upload"]
fn image_load_input_report() {
    assert!(
        !std::hint::black_box(cfg!(debug_assertions)),
        "use --release"
    );
    let output = std::path::Path::new("target/kitty");
    std::fs::create_dir_all(output).unwrap();
    let data = packets(&png_data(3840, 2160, true), "r=20,C=1");
    std::fs::write(output.join("load.bin"), &data).unwrap();
    let metrics = WindowMetrics {
        extent: Extent::new(2000, 1360),
        scale: 2.0,
        occluded: false,
    };
    for (name, command) in [
        ("idle", "sleep 2"),
        ("upload", "sleep 0.05; cat target/kitty/load.bin"),
    ] {
        let mut app = TerminalApp::with_shell(
            None,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), command.into()],
            )),
        )
        .unwrap();
        let size = app.dimensions();
        let session = Session::new("echo".into(),size,Some(Shell::new("/bin/sh".into(),vec!["-c".into(),"stty -echo; printf '\\033[HREADY'; while IFS= read -r line; do printf '\\033[H%s' \"$line\"; done".into()]))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.term.lock().grid()[TermPoint::new(Line(0), Column(0))].c != 'R' {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_micros(100));
        }
        let mut draws = Vec::new();
        let mut latency = Vec::new();
        let mut scene = Scene::new();
        let mut iterations = 0;
        loop {
            let start = Instant::now();
            app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
            draws.push(start.elapsed().as_secs_f64() * 1000.0);
            let expected = if iterations % 2 == 0 { 'A' } else { 'B' };
            let start = Instant::now();
            session.write(format!("{expected}\n").into_bytes());
            while session.term.lock().grid()[TermPoint::new(Line(0), Column(0))].c != expected {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_micros(50));
            }
            latency.push(start.elapsed().as_secs_f64() * 1000.0);
            iterations += 1;
            app.tabs[0].poll();
            if iterations >= 100 && (name == "idle" || !visible(&app).is_empty()) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        report(&format!("{name}_scene_including_lock"), draws);
        report(&format!("{name}_other_tab_pty_roundtrip"), latency);
    }
}
