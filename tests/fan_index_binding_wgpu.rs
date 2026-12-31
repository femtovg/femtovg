//! A pass binds the fan indices right before its first fan, and once. Mesa's
//! dzn forgets an index buffer when a draw without indices comes between its
//! binding and the first draw that reads it, and every fill was missing there.
//! No driver CI runs on does that, so this reads the calls from wgpu's log.
#![cfg(feature = "wgpu")]

mod common;

use std::sync::Mutex;

use femtovg::{Color, ImageFlags, Paint, Path, PixelFormat, RenderTarget};

static CALLS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

struct PassCalls;

impl log::Log for PassCalls {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("wgpu_core::command::render")
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let message = record.args().to_string();
        let name = message.split(' ').next().unwrap_or_default();
        for call in [BIND, FAN, DRAW] {
            if name == call {
                CALLS.lock().unwrap().push(call);
            }
        }
    }

    fn flush(&self) {}
}

const BIND: &str = "RenderPass::set_index_buffer";
const FAN: &str = "RenderPass::draw_indexed";
const DRAW: &str = "RenderPass::draw";

#[test]
fn a_pass_binds_the_fan_indices_at_its_first_fan() {
    let Some((device, queue)) = common::headless_device() else {
        return;
    };
    log::set_logger(&PassCalls).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    let mut line = Path::new();
    line.move_to(8.0, 8.0);
    line.line_to(56.0, 8.0);
    let mut convex = Path::new();
    convex.rect(8.0, 16.0, 16.0, 40.0);
    let mut concave = Path::new();
    concave.move_to(32.0, 16.0);
    concave.line_to(56.0, 16.0);
    concave.line_to(56.0, 56.0);
    concave.line_to(44.0, 30.0);
    concave.line_to(32.0, 56.0);
    concave.close();
    let paint = Paint::color(Color::white());

    let pixels = common::render_rgba(&device, &queue, 64, 64, Color::black(), |canvas| {
        // Three passes: strokes alone, and strokes before and between fills
        // on an image and on the canvas.
        for (target, fills) in [(true, false), (true, true), (false, true)] {
            if target {
                let image = canvas
                    .create_image_empty(64, 64, PixelFormat::Rgba8, ImageFlags::empty())
                    .unwrap();
                canvas.set_render_target(RenderTarget::Image(image));
            } else {
                canvas.set_render_target(RenderTarget::Screen);
            }
            canvas.stroke_path(&line, &paint);
            if fills {
                canvas.fill_path(&convex, &paint);
                canvas.stroke_path(&line, &paint);
                canvas.fill_path(&concave, &paint);
            }
        }
    });
    log::set_max_level(log::LevelFilter::Off);

    let at = |x: usize, y: usize| pixels[(y * 64 + x) * 4];
    assert_eq!([at(16, 36), at(44, 22)], [255, 255], "the fills are drawn");

    let calls = CALLS.lock().unwrap();
    assert!(calls.contains(&FAN) && calls.contains(&DRAW), "calls logged: {calls:?}");
    for (i, _) in calls.iter().enumerate().filter(|(_, call)| **call == BIND) {
        assert_eq!(calls.get(i + 1), Some(&FAN), "after bind {i} of {calls:?}");
    }
    let binds = calls.iter().filter(|call| **call == BIND).count();
    assert_eq!(binds, 2, "one bind for each pass with a fan: {calls:?}");
}
