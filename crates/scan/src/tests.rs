//! Tests on pictures drawn here: a sheet of known shape on a table.

use super::*;

/// Whether `p` lies inside the polygon (even-odd rule).
fn inside(points: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut hit = false;
    for i in 0..points.len() {
        let (a, b) = (points[i], points[(i + 1) % points.len()]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0])
        {
            hit = !hit;
        }
    }
    hit
}

/// Outline of a sheet with these corners whose top edge bulges outwards by `bulge` pixels.
fn outline(quad: &Quad, bulge: f32) -> Vec<[f32; 2]> {
    let [tl, tr, br, bl] = *quad;
    let mut points: Vec<[f32; 2]> = (0..=40)
        .map(|i| {
            let t = i as f32 / 40.0;
            let y = tl[1] + (tr[1] - tl[1]) * t - bulge * 4.0 * t * (1.0 - t);
            [tl[0] + (tr[0] - tl[0]) * t, y]
        })
        .collect();
    points.extend([br, bl]);
    points
}

/// A photo of a sheet: `paper` brightness on a `table` brightness, with dark text lines and,
/// when `shadow` is set, light that falls off to the right.
fn photo(width: u32, height: u32, shape: &[[f32; 2]], paper: u8, table: u8, shadow: bool) -> Image {
    let mut rgba = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            let mut v = if inside(shape, p) { paper } else { table };
            // Text keeps a margin, as on a real page.
            let line = (y % 40) < 4
                && (width / 3..width * 2 / 3).contains(&x)
                && (height / 4..height * 3 / 4).contains(&y);
            if line && inside(shape, p) {
                v = 30;
            }
            if shadow {
                v = (f32::from(v) * (1.0 - 0.45 * x as f32 / width as f32)) as u8;
            }
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    Image {
        width,
        height,
        rgba,
    }
}

fn far(a: &Quad, b: &Quad) -> f32 {
    a.iter()
        .zip(b)
        .map(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1]))
        .fold(0.0, f32::max)
}

const SHEET: Quad = [[110.0, 90.0], [470.0, 130.0], [520.0, 690.0], [70.0, 650.0]];

fn pixel(image: &Image, x: u32, y: u32) -> u8 {
    image.rgba[((y * image.width + x) * 4) as usize]
}

#[test]
fn the_corners_of_a_tilted_sheet_are_found_within_one_percent() {
    for (paper, table) in [(230, 60), (60, 210)] {
        let shot = photo(600, 800, &outline(&SHEET, 0.0), paper, table, false);
        let (found, sides) = detect(&shot).expect("a sheet");
        assert!(far(&found, &SHEET) <= 6.0, "{paper}/{table}: {found:?}");
        assert!(sides.max_bend() < 3.0, "{sides:?}");
    }
}

#[test]
fn a_scan_is_upright_rectangular_and_filled_with_paper() {
    let shot = photo(600, 800, &outline(&SHEET, 0.0), 230, 60, false);
    let scan = process(&shot, &Options::default()).unwrap();
    assert!(scan.cropped);
    let (w, h) = (scan.image.width, scan.image.height);
    assert!((355..=465).contains(&w), "{w}");
    assert!((550..=575).contains(&h), "{h}");
    // No table is left in the corners.
    for (x, y) in [(3, 3), (w - 4, 3), (w - 4, h - 4), (3, h - 4)] {
        assert!(pixel(&scan.image, x, y) > 200, "({x}, {y})");
    }
}

#[test]
fn a_curled_top_edge_is_followed_only_when_asked_for() {
    let shot = photo(600, 800, &outline(&SHEET, 24.0), 230, 60, false);
    let (found, sides) = detect(&shot).expect("a sheet");
    assert!(far(&found, &SHEET) <= 12.0, "{found:?}");
    assert!(sides.max_bend() > 15.0, "{sides:?}");

    let table_left = |flatten: bool| {
        let options = Options {
            corners: Some(SHEET),
            flatten,
            even_light: false,
            look: Look::Color,
        };
        let out = process(&shot, &options).unwrap().image;
        // The row just above the straight line between the top corners.
        (0..out.width).filter(|&x| pixel(&out, x, 1) < 120).count()
    };
    assert!(table_left(false) < 10, "straight cut keeps paper only");
    let flat = process(
        &shot,
        &Options {
            corners: Some(SHEET),
            even_light: false,
            ..Options::default()
        },
    )
    .unwrap()
    .image;
    // Following the bulge, the top row still is paper from end to end.
    let dark = (10..flat.width - 10)
        .filter(|&x| pixel(&flat, x, 2) < 120)
        .count();
    assert!(dark < 20, "{dark}");
}

#[test]
fn shadows_are_removed_and_text_stays() {
    let shot = photo(600, 800, &outline(&SHEET, 0.0), 230, 60, true);
    let options = Options {
        corners: Some(SHEET),
        ..Options::default()
    };
    let out = process(&shot, &options).unwrap().image;
    let (w, h) = (out.width, out.height);
    let (left, right) = (pixel(&out, 30, h / 2 + 20), pixel(&out, w - 30, h / 2 + 20));
    assert!(left > 225 && right > 225, "{left} {right}");
    assert!(
        (0..h).any(|y| pixel(&out, w / 2, y) < 90),
        "the lines remain"
    );

    let black = Options {
        look: Look::BlackWhite,
        ..options
    };
    let out = process(&shot, &black).unwrap().image;
    assert!(
        out.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[0] == 0 || p[0] == 255)
    );
    assert!(out.rgba.as_chunks::<4>().0.iter().any(|p| p[0] == 0));
}

#[test]
fn a_picture_without_a_sheet_is_kept_whole() {
    let flat = photo(200, 200, &full_frame(200, 200), 235, 235, false);
    assert!(detect(&flat).is_none());
    let scan = process(&flat, &Options::default()).unwrap();
    assert!(!scan.cropped);
    assert_eq!((scan.image.width, scan.image.height), (200, 200));
}

#[test]
fn unusable_input_is_refused() {
    let empty = Image {
        width: 0,
        height: 0,
        rgba: Vec::new(),
    };
    assert_eq!(
        process(&empty, &Options::default()).unwrap_err(),
        ScanError::BadImage
    );
    let short = Image {
        width: 20,
        height: 20,
        rgba: vec![0; 10],
    };
    assert_eq!(
        process(&short, &Options::default()).unwrap_err(),
        ScanError::BadImage
    );
    let huge = Image {
        width: 100_000,
        height: 100_000,
        rgba: Vec::new(),
    };
    assert_eq!(
        process(&huge, &Options::default()).unwrap_err(),
        ScanError::TooLarge
    );
    let shot = photo(100, 100, &full_frame(100, 100), 200, 200, false);
    for bad in [
        [[f32::NAN, 0.0], [90.0, 0.0], [90.0, 90.0], [0.0, 90.0]],
        [[0.0, 0.0], [0.0, 90.0], [90.0, 90.0], [90.0, 0.0]],
        [[0.0, 0.0], [900.0, 0.0], [900.0, 90.0], [0.0, 90.0]],
        [[5.0, 5.0], [5.0, 5.0], [5.0, 5.0], [5.0, 5.0]],
    ] {
        let options = Options {
            corners: Some(bad),
            ..Options::default()
        };
        assert_eq!(
            process(&shot, &options).unwrap_err(),
            ScanError::BadCorners,
            "{bad:?}"
        );
    }
}
