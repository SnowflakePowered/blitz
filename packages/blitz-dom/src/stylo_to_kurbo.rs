use crate::projection::Projection;
use euclid::{
    Angle,
    default::{Rect, Transform3D},
};
use style::{
    properties::generated::style_structs::Box as BoxStyleStruct,
    values::{
        computed::{CSSPixelLength, Rotate},
        generics::{
            box_::Perspective,
            transform::{Scale, Translate},
        },
    },
};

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
        origin.horizontal.resolve(reference_box.width()).px() as f64,
        origin.vertical.resolve(reference_box.height()).px() as f64,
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
    border_box: Rect<CSSPixelLength>,
) -> Option<Transform3D<f64>> {
    let Perspective::Length(distance) = &box_styles.perspective else {
        return None;
    };
    let origin = &box_styles.perspective_origin;
    let x = origin.horizontal.resolve(border_box.width()).px() as f64;
    let y = origin.vertical.resolve(border_box.height()).px() as f64;
    Some(
        Transform3D::translation(-x, -y, 0.0)
            .then(&Transform3D::perspective(distance.0.px().max(1.0) as f64))
            .then(&Transform3D::translation(x, y, 0.0)),
    )
}
