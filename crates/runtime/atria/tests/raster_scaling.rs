//! A scaled raster image is filtered by the software renderer, the default one.
//! Each test runs on a thread of its own, with the platform and the window of that thread.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, RenderingRotation, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle as _, Image, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};
use slint_interpreter::{Compiler, Value};

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

thread_local! {
    static PLATFORM: () = slint::platform::set_platform(Box::new(Headless)).unwrap();
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        WINDOW.with_borrow_mut(|slot| *slot = Some(Rc::clone(&window)));
        Ok(window)
    }
}

/// The red channel of `image` drawn into a `side`-pixel square, row-major.
fn draw(image: Image, side: u32) -> Vec<u8> {
    draw_rotated(image, side, RenderingRotation::NoRotation)
}

fn draw_rotated(image: Image, side: u32, rotation: RenderingRotation) -> Vec<u8> {
    PLATFORM.with(|()| ());

    let source = format!(
        "export component T inherits Window {{
            in property <image> src;
            width: {side}px;
            height: {side}px;
            background: #000000;
            Image {{ source: root.src; width: {side}px; height: {side}px; }}
        }}"
    );
    let compiled = spin_on::spin_on(Compiler::new().build_from_source(source, "t.slint".into()));
    let definition = compiled.component("T").unwrap();
    let instance = definition.create().unwrap();
    instance.set_property("src", Value::Image(image)).unwrap();
    instance.show().unwrap();
    let window = WINDOW.with_borrow(|slot| slot.clone().unwrap());
    window.set_size(PhysicalSize::new(side, side));
    let mut buffer = vec![Rgb8Pixel::default(); (side * side) as usize];
    let drew = window.draw_if_needed(|renderer| {
        renderer.set_rendering_rotation(rotation);
        renderer.render(&mut buffer, side as usize);
    });
    assert!(drew);
    buffer.iter().map(|pixel| pixel.r).collect()
}

fn image(width: u32, height: u32, pixel: impl Fn(u32, u32) -> u8) -> Image {
    let mut bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let v = pixel(x, y);
            bytes.extend_from_slice(&[v, v, v, 0xff]);
        }
    }
    Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &bytes, width, height,
    ))
}

#[test]
fn an_enlarged_checker_blends_its_neighbours() {
    let checker = image(2, 2, |x, y| if (x + y) % 2 == 0 { 255 } else { 0 });
    let pixels = draw(checker, 8);
    let top_row = &pixels[..8];
    assert_eq!(top_row[0], 255, "{top_row:?}");
    assert_eq!(top_row[7], 0, "{top_row:?}");
    assert!(
        top_row.windows(2).all(|pair| pair[0] >= pair[1]),
        "{top_row:?}"
    );
    let blended = top_row.iter().filter(|v| **v != 0 && **v != 255).count();
    assert!(blended >= 3, "{top_row:?}");
}

#[test]
fn a_shrunk_stripe_pattern_keeps_its_mean() {
    // one white pixel in three: mean 85, which sampling one pixel in sixteen cannot keep
    let stripes = image(256, 256, |x, _| if x % 3 == 0 { 255 } else { 0 });
    let pixels = draw(stripes, 16);
    for (i, v) in pixels.iter().enumerate() {
        assert!(v.abs_diff(85) <= 12, "pixel {i} is {v}");
    }
}

#[test]
fn a_rotated_enlarged_image_is_filtered_like_an_upright_one() {
    let gradient = || {
        image(4, 2, |x, y| {
            u8::try_from(x * 60 + y * 20).unwrap_or(u8::MAX)
        })
    };
    let upright = draw(gradient(), 8);
    let rotated = draw_rotated(gradient(), 8, RenderingRotation::Rotate90);
    // the image has values at multiples of 20 only, so anything else was blended
    assert!(rotated.iter().any(|v| v % 20 != 0), "{rotated:?}");
    for y in 0..8 {
        for x in 0..8 {
            let (a, b) = (upright[y * 8 + x], rotated[x * 8 + (7 - y)]);
            assert!(a.abs_diff(b) <= 2, "({x}, {y}): {a} against {b}");
        }
    }
}
