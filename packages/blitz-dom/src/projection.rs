use euclid::default::Transform3D;
use kurbo::{Affine, BezPath, ParamCurve, PathEl, PathSeg, Point, Rect, Shape};
use std::ops::Mul;

/// Geometry closer to the viewer than this (as a fraction of the perspective distance) is clipped.
const NEAR: f64 = 0.02;

/// Curves are split until the depth across each piece varies by less than this factor, at which
/// point projecting their control points is indistinguishable from projecting the curve.
const CURVE_DEPTH_RATIO: f64 = 1.02;
const MAX_CURVE_SPLITS: u32 = 6;

const FLATTEN_TOLERANCE: f64 = 0.1;

/// A transform of a flat element seen in perspective.
///
/// This is what remains of a 4x4 CSS transform matrix once it is applied to the `z = 0` plane
/// and flattened: a 3x3 matrix mapping `(x, y, 1)` to homogeneous coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    pub rows: [[f64; 3]; 3],
}

impl From<Affine> for Projection {
    fn from(affine: Affine) -> Self {
        let [a, b, c, d, e, f] = affine.as_coeffs();
        Self {
            rows: [[a, c, e], [b, d, f], [0.0, 0.0, 1.0]],
        }
    }
}

impl From<&Transform3D<f64>> for Projection {
    fn from(m: &Transform3D<f64>) -> Self {
        Self {
            rows: [
                [m.m11, m.m21, m.m41],
                [m.m12, m.m22, m.m42],
                [m.m14, m.m24, m.m44],
            ],
        }
    }
}

impl Mul for Projection {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self {
        Self {
            rows: self.rows.map(|row| {
                std::array::from_fn(|column| (0..3).map(|i| row[i] * rhs.rows[i][column]).sum())
            }),
        }
    }
}

impl Mul<Affine> for Projection {
    type Output = Self;

    fn mul(self, rhs: Affine) -> Self {
        self * Self::from(rhs)
    }
}

impl Mul<Projection> for Affine {
    type Output = Projection;

    fn mul(self, rhs: Projection) -> Projection {
        Projection::from(self) * rhs
    }
}

impl Projection {
    /// The equivalent affine transform, if every point is at the same depth.
    pub fn as_affine(&self) -> Option<Affine> {
        let [[a, c, e], [b, d, f], [g, h, w]] = self.rows;
        (g == 0.0 && h == 0.0 && w > 0.0)
            .then(|| Affine::new([a / w, b / w, c / w, d / w, e / w, f / w]))
    }

    /// Homogeneous coordinates of a point.
    fn homogeneous(&self, point: Point) -> [f64; 3] {
        self.rows.map(|[x, y, w]| x * point.x + y * point.y + w)
    }

    /// Distance of a point from the viewer, as a fraction of the perspective distance.
    /// Points at or below zero are behind the viewer.
    pub fn depth(&self, point: Point) -> f64 {
        self.homogeneous(point)[2]
    }

    /// Where a point is seen, or `None` if it is behind the viewer.
    pub fn project(&self, point: Point) -> Option<Point> {
        let [x, y, w] = self.homogeneous(point);
        (w > 0.0).then(|| Point::new(x / w, y / w))
    }

    /// The inverse projection, or `None` if the plane is seen edge-on.
    pub fn inverse(&self) -> Option<Self> {
        let m = &self.rows;
        let cofactor = |row: usize, column: usize| {
            let (r0, r1) = ((row + 1) % 3, (row + 2) % 3);
            let (c0, c1) = ((column + 1) % 3, (column + 2) % 3);
            m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0]
        };
        let determinant: f64 = (0..3)
            .map(|column| m[0][column] * cofactor(0, column))
            .sum();
        (determinant.is_finite() && determinant != 0.0).then(|| Self {
            rows: std::array::from_fn(|row| {
                std::array::from_fn(|column| cofactor(column, row) / determinant)
            }),
        })
    }

    /// The affine transform that best matches this projection around a point.
    pub fn affine_at(&self, point: Point) -> Option<Affine> {
        let [_, _, w] = self.homogeneous(point);
        let seen = self.project(point)?;
        let [[a, c, _], [b, d, _], [g, h, _]] = self.rows;
        let linear = [
            (a - seen.x * g) / w,
            (b - seen.y * g) / w,
            (c - seen.x * h) / w,
            (d - seen.y * h) / w,
        ];
        let [xx, yx, xy, yy] = linear;
        Some(Affine::new([
            xx,
            yx,
            xy,
            yy,
            seen.x - xx * point.x - xy * point.y,
            seen.y - yx * point.x - yy * point.y,
        ]))
    }

    /// Project the outline of a filled shape, clipping whatever is behind the viewer.
    pub fn project_path(&self, path: &BezPath) -> BezPath {
        let in_front = path.elements().iter().all(|element| {
            let points: &[Point] = match element {
                PathEl::MoveTo(a) | PathEl::LineTo(a) => &[*a],
                PathEl::QuadTo(a, b) => &[*a, *b],
                PathEl::CurveTo(a, b, c) => &[*a, *b, *c],
                PathEl::ClosePath => &[],
            };
            points.iter().all(|point| self.depth(*point) > NEAR)
        });
        if in_front {
            self.project_visible(path)
        } else {
            self.project_clipped(path)
        }
    }

    /// Bounding box of a projected rectangle.
    pub fn project_rect_bbox(&self, rect: Rect) -> Rect {
        self.project_path(&rect.to_path(FLATTEN_TOLERANCE))
            .bounding_box()
    }

    fn project_visible(&self, path: &BezPath) -> BezPath {
        let mut out = BezPath::new();
        let mut segments = path.segments();
        for element in path.elements() {
            match element {
                PathEl::MoveTo(point) => out.extend(self.project(*point).map(PathEl::MoveTo)),
                PathEl::LineTo(point) => out.extend(self.project(*point).map(PathEl::LineTo)),
                PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                    if let Some(segment) =
                        segments.find(|segment| !matches!(segment, PathSeg::Line(_)))
                    {
                        self.project_curve(segment, 0, &mut out);
                    }
                }
                PathEl::ClosePath => out.close_path(),
            }
        }
        out
    }

    fn project_curve(&self, curve: PathSeg, splits: u32, out: &mut BezPath) {
        let element = curve.as_path_el();
        let mut points = [curve.start(); 4];
        let count = match element {
            PathEl::MoveTo(a) | PathEl::LineTo(a) => {
                points[1] = a;
                2
            }
            PathEl::QuadTo(a, b) => {
                points[1..3].copy_from_slice(&[a, b]);
                3
            }
            PathEl::CurveTo(a, b, c) => {
                points[1..4].copy_from_slice(&[a, b, c]);
                4
            }
            PathEl::ClosePath => return,
        };
        let depths = points[..count].iter().map(|point| self.depth(*point));
        let (near, far) = depths.fold((f64::INFINITY, 0.0_f64), |(near, far), depth| {
            (near.min(depth), far.max(depth))
        });
        if far > near * CURVE_DEPTH_RATIO && splits < MAX_CURVE_SPLITS {
            let (first, second) = curve.subdivide();
            self.project_curve(first, splits + 1, out);
            self.project_curve(second, splits + 1, out);
            return;
        }
        let seen = |point: Point| self.project(point).unwrap_or_default();
        out.push(match element {
            PathEl::QuadTo(a, b) => PathEl::QuadTo(seen(a), seen(b)),
            PathEl::CurveTo(a, b, c) => PathEl::CurveTo(seen(a), seen(b), seen(c)),
            other => other,
        });
    }

    fn project_clipped(&self, path: &BezPath) -> BezPath {
        let mut out = BezPath::new();
        let mut polygon: Vec<Point> = Vec::new();
        kurbo::flatten(path, FLATTEN_TOLERANCE, |element| match element {
            PathEl::MoveTo(point) => {
                self.project_polygon(&polygon, &mut out);
                polygon.clear();
                polygon.push(point);
            }
            PathEl::LineTo(point) => polygon.push(point),
            _ => {}
        });
        self.project_polygon(&polygon, &mut out);
        out
    }

    fn project_polygon(&self, polygon: &[Point], out: &mut BezPath) {
        let mut visible = Vec::with_capacity(polygon.len() + 1);
        for (index, &end) in polygon.iter().enumerate() {
            let start = polygon[(index + polygon.len() - 1) % polygon.len()];
            let (from, to) = (self.depth(start) - NEAR, self.depth(end) - NEAR);
            if (from > 0.0) != (to > 0.0) {
                visible.extend(self.project(start.lerp(end, from / (from - to))));
            }
            if to > 0.0 {
                visible.extend(self.project(end));
            }
        }
        if visible.len() < 3 {
            return;
        }
        out.move_to(visible[0]);
        visible[1..].iter().for_each(|point| out.line_to(*point));
        out.close_path();
    }
}
