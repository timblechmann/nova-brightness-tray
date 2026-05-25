use std::path::Path;

// ---- Sun parameters (fraction of icon size) ----
// These match the tray icon proportions in main.rs
const BODY_RADIUS: f64 = 0.278;
const RAY_INNER_LONG: f64 = 0.25;
const RAY_OUTER_LONG: f64 = 0.417;
const RAY_INNER_SHORT: f64 = 0.222;
const RAY_OUTER_SHORT: f64 = 0.361;
const RAY_WIDTH: f64 = 0.055;

// ---- Iconset sizes for .icns ----
const ICONSET_SIZES: &[(u32, &str)] = &[
    (16, "icon_16x16.png"),
    (32, "icon_16x16@2x.png"),
    (32, "icon_32x32.png"),
    (64, "icon_32x32@2x.png"),
    (128, "icon_128x128.png"),
    (256, "icon_128x128@2x.png"),
    (256, "icon_256x256.png"),
    (512, "icon_256x256@2x.png"),
    (512, "icon_512x512.png"),
    (1024, "icon_512x512@2x.png"),
];

fn render_sun(size: u32) -> Vec<u8> {
    let w = size as f64;
    let hw = w / 2.0;
    let body_r = BODY_RADIUS * w;
    let ray_inner_long = RAY_INNER_LONG * w;
    let ray_outer_long = RAY_OUTER_LONG * w;
    let ray_inner_short = RAY_INNER_SHORT * w;
    let ray_outer_short = RAY_OUTER_SHORT * w;
    let ray_w2 = RAY_WIDTH * w / 2.0;

    // Precompute ray directions
    struct Ray {
        dx: f64,
        dy: f64,
        inner: f64,
        outer: f64,
    }
    let rays: Vec<Ray> = (0..12)
        .map(|i| {
            let deg = i as f64 * 30.0;
            let rad = deg * std::f64::consts::PI / 180.0;
            let (inner, outer) = if i % 2 == 0 {
                (ray_inner_long, ray_outer_long)
            } else {
                (ray_inner_short, ray_outer_short)
            };
            Ray {
                dx: rad.cos(),
                dy: rad.sin(),
                inner,
                outer,
            }
        })
        .collect();

    let mut pixels = vec![0u8; (size as usize) * (size as usize) * 4];
    for y in 0..size {
        for x in 0..size {
            let px = x as f64 + 0.5 - hw;
            let py = y as f64 + 0.5 - hw;
            let dist_from_center = (px * px + py * py).sqrt();

            // Check body
            if dist_from_center <= body_r {
                pixels[((y * size + x) * 4 + 0) as usize] = 255;
                pixels[((y * size + x) * 4 + 1) as usize] = 255;
                pixels[((y * size + x) * 4 + 2) as usize] = 255;
                pixels[((y * size + x) * 4 + 3) as usize] = 255;
                continue;
            }

            // Check rays
            let mut is_ray = false;
            for ray in &rays {
                let t = px * ray.dx + py * ray.dy; // project onto ray direction
                if t >= ray.inner && t <= ray.outer {
                    let perp_dist = (px * -ray.dy + py * ray.dx).abs();
                    if perp_dist <= ray_w2 {
                        is_ray = true;
                        break;
                    }
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            if is_ray {
                pixels[idx + 0] = 255;
                pixels[idx + 1] = 255;
                pixels[idx + 2] = 255;
                pixels[idx + 3] = 255;
            } else {
                pixels[idx + 0] = 0;
                pixels[idx + 1] = 0;
                pixels[idx + 2] = 0;
                pixels[idx + 3] = 255;
            }
        }
    }
    pixels
}

fn write_png(path: &Path, size: u32, pixels: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let ref mut w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(pixels).unwrap();
}

fn scale_image(src: &[u8], src_size: u32, dst_size: u32) -> Vec<u8> {
    let ratio = src_size as f64 / dst_size as f64;
    let mut dst = vec![0u8; (dst_size as usize) * (dst_size as usize) * 4];
    for dy in 0..dst_size {
        for dx in 0..dst_size {
            let sx = (dx as f64 + 0.5) * ratio - 0.5;
            let sy = (dy as f64 + 0.5) * ratio - 0.5;
            let ix = sx.max(0.0).min((src_size - 1) as f64) as usize;
            let iy = sy.max(0.0).min((src_size - 1) as f64) as usize;
            let si = (iy * src_size as usize + ix) * 4;
            let di = (dy * dst_size + dx) * 4;
            dst[di as usize + 0] = src[si + 0];
            dst[di as usize + 1] = src[si + 1];
            dst[di as usize + 2] = src[si + 2];
            dst[di as usize + 3] = src[si + 3];
        }
    }
    dst
}

fn main() {
    // Link frameworks (used by main binary)
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=CoreGraphics");
    println!("cargo:rustc-link-lib=framework=IOKit");

    // --- Generate AppIcon.icns ---
    let out_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let iconset_dir = Path::new(&out_dir)
        .join("target")
        .join("NovaBrightness.iconset");
    let _ = std::fs::remove_dir_all(&iconset_dir);
    std::fs::create_dir_all(&iconset_dir).unwrap();

    let manifest_dir = Path::new(&out_dir).to_owned();
    let icon_classes_present = std::env::var("CARGO_CFG_TARGET_OS")
        .map(|os| os == "macos")
        .unwrap_or(false);

    // Render at full 1024px
    let full = render_sun(1024);

    for &(size, name) in ICONSET_SIZES {
        let pixels = if size == 1024 {
            full.clone()
        } else {
            scale_image(&full, 1024, size)
        };
        write_png(&iconset_dir.join(name), size, &pixels);
    }

    // Convert iconset to .icns via iconutil (macOS)
    let icns_dst = manifest_dir.join("scripts").join("AppIcon.icns");
    if icon_classes_present {
        let status = std::process::Command::new("iconutil")
            .args(["-c", "icns"])
            .arg(&iconset_dir)
            .args(["-o", &icns_dst.to_string_lossy()])
            .status();

        match status {
            Ok(s) if s.success() => {
                println!("cargo:warning=AppIcon.icns generated");
            }
            Ok(s) => {
                println!("cargo:warning=iconutil failed (exit {})", s);
            }
            Err(e) => {
                println!("cargo:warning=iconutil not found: {}", e);
            }
        }
    } else {
        println!("cargo:warning=Skipping .icns generation (not on macOS)");
    }

    // Cleanup
    let _ = std::fs::remove_dir_all(&iconset_dir);
}
