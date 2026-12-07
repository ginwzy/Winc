use super::*;

/// 物理像素 (`x`, `y`) 是否与左上角圆弧所在的圆相交：像素上离圆心最近的点在圆内。
fn touches_arc(x: u16, y: u16, radius: f32) -> bool {
    let dx = (radius - f32::from(x) - 1.0).max(0.0);
    let dy = (radius - f32::from(y) - 1.0).max(0.0);
    dx * dx + dy * dy < radius * radius
}

#[test]
fn no_shape_without_room_for_corners() {
    assert!(corner_rects(100, 100, 0.0).is_none());
    assert!(corner_rects(100, 100, -1.0).is_none());
    assert!(corner_rects(100, 31, 16.0).is_none());
    assert!(corner_rects(31, 100, 15.5).is_none());
    assert!(corner_rects(40_000, 100, 16.0).is_none());
    assert!(corner_rects(32, 32, 16.0).is_some());
}

#[test]
fn rows_cover_the_window_once() {
    for radius in [1.0, 5.0, 12.5, 16.0, 19.2, 24.0] {
        let (width, height) = (200u16, 120u16);
        let rects = corner_rects(width.into(), height.into(), radius).unwrap();
        let mut covered = vec![0; usize::from(height)];
        for rect in &rects {
            assert!(rect.x >= 0 && rect.y >= 0);
            assert_eq!(
                rect.x as u16 * 2 + rect.width,
                width,
                "symmetric, radius {radius}"
            );
            for y in rect.y as u16..rect.y as u16 + rect.height {
                covered[usize::from(y)] += 1;
            }
        }
        assert!(covered.iter().all(|&n| n == 1), "radius {radius}");
    }
}

#[test]
fn keeps_exactly_the_pixels_touching_the_arc() {
    for radius in [1.0, 5.0, 12.5, 16.0, 19.2, 24.0] {
        let rects = corner_rects(200, 120, radius).unwrap();
        for rect in rects.iter().filter(|rect| rect.height == 1 && rect.y < 60) {
            let y = rect.y as u16;
            let inset = rect.x as u16;
            assert!(touches_arc(inset, y, radius), "radius {radius}, row {y}");
            if inset > 0 {
                assert!(
                    !touches_arc(inset - 1, y, radius),
                    "radius {radius}, row {y}"
                );
            }
        }
    }
}

#[test]
fn bottom_rows_mirror_top_rows() {
    let rects = corner_rects(200, 120, 16.0).unwrap();
    for pair in rects[..32].chunks(2) {
        assert_eq!(pair[0].x, pair[1].x);
        assert_eq!(pair[0].y as u16 + pair[1].y as u16, 119);
    }
}
