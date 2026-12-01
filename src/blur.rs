// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The wallpaper's frosted layer.
//!
//! GTK has no blur filter, so the blur is made here: the image is decoded by
//! GDK, downloaded as RGBA, reduced to a size no larger than [`MAX_EDGE`], and
//! smoothed with three separable box passes.  The reduced texture is scaled up
//! by the GPU when it is drawn, which is what makes a large radius cheap and
//! smooth rather than a slow full-resolution convolution.
//!
//! Nothing here reads a setting or touches a widget: [`texture`] is given a path
//! and a radius, and the lock screen decides when to call it.  The pixel work
//! is pure and tested without a display.

use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::prelude::*;
use gtk4::prelude::*;

/// The longest edge the blurred copy keeps.  The result is stretched over the
/// screen, so more detail than this is invisible and only costs time.
pub const MAX_EDGE: u32 = 640;

/// A wallpaper texture, blurred by `radius` pixels.
///
/// `radius == 0` answers the decoded image unchanged.  A path that is not a
/// readable image answers `None`; the lock screen then keeps its colour
/// background rather than failing to present.
pub fn texture(path: &str, radius: u32) -> Option<gdk::Texture> {
    let texture = gdk::Texture::from_filename(path).ok()?;

    if radius == 0 {
        return Some(texture);
    }

    let width = texture.width();
    let height = texture.height();

    if width <= 0 || height <= 0 {
        return None;
    }

    let mut downloader = gdk::TextureDownloader::new(&texture);

    downloader.set_format(gdk::MemoryFormat::R8g8b8a8);

    let (bytes, stride) = downloader.download_bytes();
    let data = bytes.as_ref();
    let row_bytes = width as usize * 4;
    let mut pixels = Vec::with_capacity(row_bytes * height as usize);

    for row in 0..height as usize {
        let start = row * stride;

        pixels.extend_from_slice(data.get(start..start + row_bytes)?);
    }

    let (small_width, small_height) =
        scaled_size(width as usize, height as usize, MAX_EDGE as usize);
    let small = downsample(
        &pixels,
        width as usize,
        height as usize,
        small_width,
        small_height,
    );
    let scale = small_width as f32 / width as f32;
    let blur_radius = ((radius as f32 * scale) / 2.0).round().max(1.0) as usize;
    let blurred = blur_rgba(&small, small_width, small_height, blur_radius);
    let bytes = glib::Bytes::from_owned(blurred);

    let texture = gdk::MemoryTexture::new(
        small_width as i32,
        small_height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        small_width * 4,
    );

    Some(texture.upcast())
}

/// The dimensions of a copy whose longest edge is at most `maximum`.
pub fn scaled_size(width: usize, height: usize, maximum: usize) -> (usize, usize) {
    let longest = width.max(height);

    if longest <= maximum || longest == 0 {
        return (width.max(1), height.max(1));
    }

    let scale = maximum as f64 / longest as f64;

    (
        ((width as f64 * scale).round() as usize).max(1),
        ((height as f64 * scale).round() as usize).max(1),
    )
}

/// Bilinear reduction to `target_width` by `target_height`, opaque.
pub fn downsample(
    source: &[u8],
    width: usize,
    height: usize,
    target_width: usize,
    target_height: usize,
) -> Vec<u8> {
    let mut target = vec![0u8; target_width * target_height * 4];

    if width == 0 || height == 0 || target_width == 0 || target_height == 0 {
        return target;
    }

    for y in 0..target_height {
        let source_y = ((y as f32 + 0.5) * height as f32 / target_height as f32 - 0.5)
            .clamp(0.0, (height - 1) as f32);
        let y0 = source_y.floor() as usize;
        let y1 = (y0 + 1).min(height - 1);
        let fy = source_y - y0 as f32;

        for x in 0..target_width {
            let source_x = ((x as f32 + 0.5) * width as f32 / target_width as f32 - 0.5)
                .clamp(0.0, (width - 1) as f32);
            let x0 = source_x.floor() as usize;
            let x1 = (x0 + 1).min(width - 1);
            let fx = source_x - x0 as f32;
            let top_left = (y0 * width + x0) * 4;
            let top_right = (y0 * width + x1) * 4;
            let bottom_left = (y1 * width + x0) * 4;
            let bottom_right = (y1 * width + x1) * 4;
            let out = (y * target_width + x) * 4;

            for channel in 0..3 {
                let top = lerp(
                    source[top_left + channel] as f32,
                    source[top_right + channel] as f32,
                    fx,
                );
                let bottom = lerp(
                    source[bottom_left + channel] as f32,
                    source[bottom_right + channel] as f32,
                    fx,
                );

                target[out + channel] = lerp(top, bottom, fy).round() as u8;
            }

            target[out + 3] = 255;
        }
    }

    target
}

/// Three separable box passes: close enough to a Gaussian for a wallpaper, and
/// linear in the number of pixels.
pub fn blur_rgba(source: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    if radius == 0 || width == 0 || height == 0 {
        return source.to_vec();
    }

    let mut data = box_blur(source, width, height, radius);

    data = box_blur(&data, width, height, radius);
    data = box_blur(&data, width, height, radius);

    data
}

fn box_blur(source: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    let mut output = vec![0u8; source.len()];
    let mut prefix = vec![[0u32; 3]; width + 1];

    for y in 0..height {
        prefix[0] = [0; 3];

        for x in 0..width {
            let index = (y * width + x) * 4;
            let previous = prefix[x];

            prefix[x + 1] = [
                previous[0] + u32::from(source[index]),
                previous[1] + u32::from(source[index + 1]),
                previous[2] + u32::from(source[index + 2]),
            ];
        }

        for x in 0..width {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(width - 1);
            let count = (right - left + 1) as u32;
            let index = (y * width + x) * 4;

            for channel in 0..3 {
                output[index + channel] =
                    ((prefix[right + 1][channel] - prefix[left][channel]) / count) as u8;
            }

            output[index + 3] = 255;
        }
    }

    let mut column = vec![[0u32; 3]; height + 1];

    for x in 0..width {
        column[0] = [0; 3];

        for y in 0..height {
            let index = (y * width + x) * 4;
            let previous = column[y];

            column[y + 1] = [
                previous[0] + u32::from(output[index]),
                previous[1] + u32::from(output[index + 1]),
                previous[2] + u32::from(output[index + 2]),
            ];
        }

        for y in 0..height {
            let top = y.saturating_sub(radius);
            let bottom = (y + radius).min(height - 1);
            let count = (bottom - top + 1) as u32;
            let index = (y * width + x) * 4;

            for channel in 0..3 {
                output[index + channel] =
                    ((column[bottom + 1][channel] - column[top][channel]) / count) as u8;
            }

            output[index + 3] = 255;
        }
    }

    output
}

fn lerp(from: f32, to: f32, amount: f32) -> f32 {
    from + (to - from) * amount
}

#[cfg(test)]
mod tests {
    use super::{blur_rgba, downsample, scaled_size};

    #[test]
    fn a_copy_keeps_its_aspect_ratio_under_the_longest_edge() {
        assert_eq!(scaled_size(1920, 1080, 640), (640, 360));
        assert_eq!(scaled_size(1080, 1920, 640), (360, 640));
        assert_eq!(scaled_size(320, 200, 640), (320, 200));
        assert_eq!(scaled_size(0, 0, 640), (1, 1));
    }

    #[test]
    fn a_blur_spreads_the_middle_into_its_neighbours() {
        let source = [
            0, 0, 0, 255, //
            255, 255, 255, 255, //
            0, 0, 0, 255,
        ];
        let blurred = blur_rgba(&source, 3, 1, 1);

        assert_eq!(blurred.len(), source.len());
        assert!(blurred[4] < 255, "the bright pixel was smoothed");
        assert!(blurred[0] > 0, "the dark pixel received light");
        assert_eq!(blurred[3], 255);
    }

    #[test]
    fn a_zero_radius_is_the_original_pixels() {
        let source = [1, 2, 3, 255, 4, 5, 6, 255];

        assert_eq!(blur_rgba(&source, 2, 1, 0), source);
    }

    #[test]
    fn a_reduction_averages_its_source() {
        let source = [
            0, 0, 0, 255, //
            100, 100, 100, 255, //
            200, 200, 200, 255, //
            255, 255, 255, 255,
        ];
        let reduced = downsample(&source, 2, 2, 1, 1);

        assert_eq!(reduced.len(), 4);
        assert_eq!(reduced[3], 255);
        assert!(reduced[0] > 100 && reduced[0] < 200);
    }
}
