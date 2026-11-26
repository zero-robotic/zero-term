//! Reproducible release benchmarks, shared unchanged with the baseline checkout.
use super::*;
use alacritty_terminal::{term::test::TermSize, tty::Shell, vte::ansi::Processor};
use std::time::Instant;
use zui_paint::{Frame, OffscreenRenderer, RenderLimits};
use zui_types::Extent;

fn stopped_app() -> TerminalApp {
    let mut app = TerminalApp::with_shell(
        None,
        Some(Shell::new(
            "/bin/sh".into(),
            vec!["-c".into(), "exit".into()],
        )),
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !app.tabs[0].exited && Instant::now() < until {
        app.tabs[0].poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(app.tabs[0].exited);
    app
}
fn report(name: &str, mut values: Vec<f64>, unit: &str) {
    values.sort_by(f64::total_cmp);
    println!(
        "BENCH {name} n={} median={:.6} p95={:.6} min={:.6} max={:.6} unit={unit}",
        values.len(),
        values[values.len() / 2],
        values[(values.len() * 95 / 100).min(values.len() - 1)],
        values[0],
        values[values.len() - 1]
    );
}
#[test]
#[ignore = "release benchmark: real PTY and GPU; run with --nocapture --test-threads=1"]
fn performance_report() {
    assert!(
        !std::hint::black_box(cfg!(debug_assertions)),
        "use --release"
    );
    let mut app = stopped_app();
    let mut parser: Processor = Processor::new();
    let text = "\x1b[32mhello 中文 0123456789\x1b[0m terminal output\r\n".repeat(4096);
    let mut parse_times = Vec::new();
    for round in 0..13 {
        let mut term = app.tabs[0].term.lock();
        let start = Instant::now();
        for _ in 0..32 {
            parser.advance(&mut *term, text.as_bytes());
        }
        let secs = start.elapsed().as_secs_f64();
        std::hint::black_box(term.grid());
        if round >= 3 {
            parse_times.push(text.len() as f64 * 32.0 / secs / 1048576.0);
        }
    }
    report("parse_text", parse_times, "MiB/s");
    let metrics = WindowMetrics {
        extent: Extent::new(2000, 1360),
        scale: 2.0,
        occluded: false,
    };
    let mut gpu =
        pollster::block_on(zui_render_gpu::GpuRenderer::new(RenderLimits::default())).unwrap();
    println!("ADAPTER {}", gpu.adapter_name());
    let mut draw = Vec::new();
    let mut frames = Vec::new();
    let mut scene = Scene::new();
    for round in 0..120 {
        let start = Instant::now();
        app.draw(&mut scene, metrics, Duration::ZERO).unwrap();
        if round >= 20 {
            draw.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        let start = Instant::now();
        std::hint::black_box(
            gpu.render(
                &scene,
                Frame {
                    extent: metrics.extent,
                    scale: metrics.scale,
                    background: BG,
                },
            )
            .unwrap(),
        );
        if round >= 20 {
            frames.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        app.tabs[0]
            .term
            .lock()
            .scroll_display(Scroll::Delta(if round % 2 == 0 { 1 } else { -1 }));
    }
    report("text_scene", draw, "ms");
    report("text_gpu_readback", frames, "ms");
    // A real shell round trip, measured through PTY -> parser -> grid visibility.
    let size = app.dimensions();
    let session = Session::new("bench".into(),size,Some(Shell::new("/bin/sh".into(),vec!["-c".into(),"stty -echo; printf '\\033[2J\\033[HREADY'; while IFS= read -r line; do printf '\\033[H%s' \"$line\"; done".into()]))).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        if session.term.lock().grid()[TermPoint::new(Line(0), Column(0))].c == 'R' {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_micros(100));
    }
    let mut latency = Vec::new();
    for i in 0..120 {
        let expected = if i % 2 == 0 { 'A' } else { 'B' };
        let start = Instant::now();
        session.write(format!("{expected}\n").into_bytes());
        loop {
            if session.term.lock().grid()[TermPoint::new(Line(0), Column(0))].c == expected {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_micros(50));
        }
        if i >= 20 {
            latency.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    report("pty_roundtrip", latency, "ms");
    // PTY streaming throughput includes OS reads and real terminal locking.
    let line = "hello terminal 0123456789";
    let command=format!("i=0; while [ $i -lt 20000 ]; do printf '{line}\\r\\n'; i=$((i+1)); done; printf '\\033[HDONE'");
    let mut throughput = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        let mut output = Session::new(
            "stream".into(),
            size,
            Some(Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), command.clone()],
            )),
        )
        .unwrap();
        while !output.exited {
            assert!(start.elapsed() < Duration::from_secs(30));
            output.poll();
            std::thread::sleep(Duration::from_micros(100));
        }
        assert_eq!(
            output.term.lock().grid()[TermPoint::new(Line(0), Column(0))].c,
            'D'
        );
        throughput
            .push(((line.len() + 2) * 20000) as f64 / start.elapsed().as_secs_f64() / 1048576.0);
    }
    report("pty_stream", throughput, "MiB/s");
    let _ = TermSize::new(80, 24);
}
