use super::*;

type Point = [f64; 2];

// Map the local border box onto the session's quad, including CSS perspective.
pub(super) fn offset_point(model: &Value, offset: Point) -> RwResult<Option<Point>> {
    let w = model["width"].as_f64().unwrap_or_default();
    let h = model["height"].as_f64().unwrap_or_default();
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let [x0, y0, x1, y1, x2, y2, x3, y3]: [f64; 8] =
        serde_json::from_value(model["border"].clone())?;
    let (u, v) = (offset[0] / w, offset[1] / h);
    let (ax, ay) = (x1 - x2, y1 - y2);
    let (bx, by) = (x3 - x2, y3 - y2);
    let (cx, cy) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
    let det = ax * by - bx * ay;
    if det.abs() < f64::EPSILON {
        return Ok(None);
    }
    let g = (cx * by - bx * cy) / det;
    let k = (ax * cy - cx * ay) / det;
    let project = |a: f64, b: f64, d: f64| {
        a + ((b - a) * u * (1.0 + g) + (d - a) * v * (1.0 + k)) / (1.0 + g * u + k * v)
    };
    let point = [project(x0, x1, x3), project(y0, y1, y3)];
    Ok(point.iter().all(|x| x.is_finite()).then_some(point))
}

fn area(points: &[Point]) -> f64 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a[0] * b[1] - a[1] * b[0])
        .sum::<f64>()
        .abs()
        / 2.0
}

fn clip(points: Vec<Point>, axis: usize, limit: f64, upper: bool) -> Vec<Point> {
    let inside = |p: Point| {
        if upper {
            p[axis] <= limit
        } else {
            p[axis] >= limit
        }
    };
    let Some(mut last) = points.last().copied() else {
        return points;
    };
    let mut result = Vec::new();
    for next in points {
        if inside(next) != inside(last) {
            let ratio = (limit - last[axis]) / (next[axis] - last[axis]);
            let mut hit = [limit; 2];
            let other = 1 - axis;
            hit[other] = last[other] + (next[other] - last[other]) * ratio;
            result.push(hit);
        }
        if inside(next) {
            result.push(next);
        }
        last = next;
    }
    result
}

pub(super) fn point(quads: &Value, viewport: Point) -> RwResult<Option<Point>> {
    let mut polygons = serde_json::from_value::<Vec<[f64; 8]>>(quads.clone())?
        .into_iter()
        .map(|q| vec![[q[0], q[1]], [q[2], q[3]], [q[4], q[5]], [q[6], q[7]]])
        .collect::<Vec<_>>();
    polygons.sort_by_key(|p| area(p) < 1.01);
    for mut polygon in polygons {
        for (axis, limit) in viewport.into_iter().enumerate() {
            polygon = clip(clip(polygon, axis, 0.0, false), axis, limit, true);
        }
        if area(&polygon) > 0.99 {
            let center =
                |i: usize| polygon.iter().map(|p| p[i]).sum::<f64>() / polygon.len() as f64;
            return Ok(Some([center(0), center(1)]));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_quad_centers() {
        for (border, expected) in [
            ([400, 20, 800, 20, 800, 100, 400, 100], Some([420., 40.])),
            ([100, 0, 100, 200, 60, 200, 60, 0], Some([90., 10.])),
            ([0; 8], None),
        ] {
            assert_eq!(
                offset_point(
                    &json!({"width":200,"height":40,"border":border}),
                    [10., 10.]
                )
                .unwrap(),
                expected
            );
        }
        for (quads, expected) in [
            (json!([]), None),
            (json!([[10, 0, 20, 0, 20, 4, 10, 4]]), None),
            (json!([[-4, 1, 6, 1, 6, 5, -4, 5]]), Some([3., 3.])),
            (json!([[-2, 5, 2, 1, 6, 5, 2, 9]]), Some([2., 5.])),
            (
                json!([[0, 0, 1, 0, 1, 1, 0, 1], [2, 2, 8, 2, 8, 6, 2, 6]]),
                Some([5., 4.]),
            ),
        ] {
            assert_eq!(point(&quads, [10., 10.]).unwrap(), expected);
        }
    }
}
