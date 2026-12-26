use crate::projection::Projection;
use euclid::{
    Angle,
    default::{Point2D, Rect, Size2D, Transform3D},
};
use style::{
    properties::generated::style_structs::Box as BoxStyleStruct,
    values::{
        computed::{CSSPixelLength, Rotate, TransformBox},
        generics::{
            box_::Perspective,
            transform::{Scale, Translate},
        },
    },
};

/// Compute the transform reference box for an element with a CSS layout box,
/// in the element's border-box local coordinate space.
///
/// Per CSS Transforms 1 §5 (`transform-box`), for elements with an associated
/// CSS layout box, `content-box` and `fill-box` use the content box, while
/// `border-box`, `stroke-box`, and `view-box` use the border box.
pub fn css_transform_reference_box(
    layout: &taffy::Layout,
    transform_box: TransformBox,
) -> Rect<CSSPixelLength> {
    match transform_box {
        TransformBox::ContentBox | TransformBox::FillBox => {
            let left = layout.border.left + layout.padding.left;
            let top = layout.border.top + layout.padding.top;
            let width =
                (layout.size.width - left - layout.border.right - layout.padding.right).max(0.0);
            let height =
                (layout.size.height - top - layout.border.bottom - layout.padding.bottom).max(0.0);
            Rect::new(
                Point2D::new(CSSPixelLength::new(left), CSSPixelLength::new(top)),
                Size2D::new(CSSPixelLength::new(width), CSSPixelLength::new(height)),
            )
        }
        TransformBox::BorderBox | TransformBox::StrokeBox | TransformBox::ViewBox => Rect::new(
            Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
            Size2D::new(
                CSSPixelLength::new(layout.size.width),
                CSSPixelLength::new(layout.size.height),
            ),
        ),
    }
}

// 6. Current Transformation Matrix
//
// The transformation matrix is computed from the transform, transform-origin, translate, rotate, scale, and offset properties as follows:
//
//   - Start with the identity matrix.
//   - Translate by the computed X, Y, and Z values of transform-origin.
//   - Translate by the computed X, Y, and Z values of translate.
//   - Rotate by the computed <angle> about the specified axis of rotate.
//   - Scale by the computed X, Y, and Z values of scale.
//   - Translate and rotate by the transform specified by offset.
//   - Multiply by each of the transform functions in transform from left to right.
//   - Translate by the negated computed X, Y and Z values of transform-origin.
//
// <https://drafts.csswg.org/css-transforms-2/#ctm>
///
/// The result is flattened into the plane of the parent, as for `transform-style: flat`.
/// `perspective` is the parent's, from [`resolve_perspective`].
pub fn resolve_transform(
    box_styles: &BoxStyleStruct,
    reference_box: Rect<CSSPixelLength>,
    perspective: Option<Transform3D<f64>>,
) -> Option<Projection> {
    let translate = match &box_styles.translate {
        Translate::None => None,
        Translate::Translate(x, y, z) => Some(Transform3D::translation(
            x.resolve(reference_box.width()).px() as f64,
            y.resolve(reference_box.height()).px() as f64,
            z.px() as f64,
        )),
    };

    let rotate = match &box_styles.rotate {
        Rotate::None => None,
        Rotate::Rotate(angle) => Some((0.0, 0.0, 1.0, angle)),
        Rotate::Rotate3D(x, y, z, angle) => Some((*x as f64, *y as f64, *z as f64, angle)),
    }
    .and_then(|(x, y, z, angle)| {
        let length = (x * x + y * y + z * z).sqrt();
        (length > 0.0).then(|| {
            Transform3D::rotation(
                x / length,
                y / length,
                z / length,
                Angle::radians(angle.radians64()),
            )
        })
    });

    let scale = match &box_styles.scale {
        Scale::None => None,
        Scale::Scale(x, y, z) => Some(Transform3D::scale(*x as f64, *y as f64, *z as f64)),
    };

    let transform = (!box_styles.transform.0.is_empty())
        .then(|| {
            box_styles
                .transform
                .to_transform_3d_matrix_f64(Some(&reference_box))
                .ok()
        })
        .flatten()
        .map(|(matrix, _has_3d)| matrix);

    // TODO: support the "offset" property
    // <https://developer.mozilla.org/en-US/docs/Web/CSS/Reference/Properties/offset>

    // Transforms are listed innermost first: `then` applies its argument after its receiver.
    let resolved = [transform, scale, rotate, translate]
        .into_iter()
        .flatten()
        .reduce(|inner, outer| inner.then(&outer))?;

    let origin = &box_styles.transform_origin;
    let (x, y, z) = (
        (reference_box.origin.x + origin.horizontal.resolve(reference_box.width())).px() as f64,
        (reference_box.origin.y + origin.vertical.resolve(reference_box.height())).px() as f64,
        origin.depth.px() as f64,
    );
    let mut resolved = Transform3D::translation(-x, -y, -z)
        .then(&resolved)
        .then(&Transform3D::translation(x, y, z));
    if let Some(perspective) = perspective {
        resolved = resolved.then(&perspective);
    }

    let projection = Projection::from(&resolved);
    (projection != Projection::from(kurbo::Affine::IDENTITY)).then_some(projection)
}

/// The `perspective` an element gives its children, in its own border box coordinates.
pub fn resolve_perspective(
    box_styles: &BoxStyleStruct,
    border_box: taffy::Size<f32>,
) -> Option<Transform3D<f64>> {
    let Perspective::Length(distance) = &box_styles.perspective else {
        return None;
    };
    let origin = &box_styles.perspective_origin;
    let size = border_box.map(CSSPixelLength::new);
    let x = origin.horizontal.resolve(size.width).px() as f64;
    let y = origin.vertical.resolve(size.height).px() as f64;
    Some(
        Transform3D::translation(-x, -y, 0.0)
            .then(&Transform3D::perspective(distance.0.px().max(1.0) as f64))
            .then(&Transform3D::translation(x, y, 0.0)),
    )
}
