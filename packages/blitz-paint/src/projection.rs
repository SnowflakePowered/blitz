use anyrender::recording::{BoxShadowCommand, GlyphRunCommand, RenderCommand};
use anyrender::{AntiAliasing, Glyph, Paint, PaintScene, Scene};
use blitz_dom::{NodeId, Projection};
use kurbo::{Affine, BezPath, Point, Rect, Shape, Stroke, StrokeOpts};
use peniko::{Extend, Fill, Gradient, GradientKind, Style, color::Srgb};
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{LocationRef, NormalizedCoord, Size},
    outline::{DrawSettings, OutlineGlyph, OutlinePen},
};

pub struct ProjectedLayer {
    pub node_id: NodeId,
    pub projection: Projection,
    pub viewport: Rect,
    pub bounds: Rect,
    pub scene: Scene,
}

impl ProjectedLayer {
    pub fn paint(target: &mut impl PaintScene, layer: Self) {
        ProjectedPainter {
            scene: target,
            projection: layer.projection,
            viewport: layer.viewport,
        }
        .paint(layer.scene);
    }
}

const TOLERANCE: f64 = 0.1;

/// Tiles of a brush seen in perspective stop splitting at this size.
const MIN_TILE: f64 = 8.0;

/// How far a tile of an image may stray from its place, in device pixels.
const IMAGE_ERROR: f64 = 0.75;

/// How far a tile of a linear gradient may stray, as a fraction of the gradient's length.
const GRADIENT_ERROR: f64 = 0.004;

/// How far the color of a tile of a linear gradient may stray, in premultiplied units.
const COLOR_ERROR: f64 = 1.0 / 255.0;

/// Draws recorded commands as seen through a [`Projection`].
///
/// Renderers only support affine transforms, but a projection keeps straight lines straight, so
/// shapes and glyph outlines are projected exactly. Brushes other than solid colors are drawn as
/// pixel-aligned tiles, each under the affine transform matching the projection at its center.
pub(crate) struct ProjectedPainter<'a, S> {
    pub(crate) scene: &'a mut S,
    pub(crate) projection: Projection,
    pub(crate) viewport: Rect,
}

impl<S: PaintScene> ProjectedPainter<'_, S> {
    pub(crate) fn paint(&mut self, recorded: Scene) {
        for command in recorded.commands {
            self.paint_command(command);
        }
    }

    fn paint_command(&mut self, command: RenderCommand) {
        match command {
            RenderCommand::PushLayer(layer) => self.scene.push_layer(
                layer.fill,
                layer.blend,
                layer.alpha,
                Affine::IDENTITY,
                &self.project(layer.transform, &layer.clip),
                layer.filter,
                layer.backdrop_filter,
            ),
            RenderCommand::PushClipLayer(clip) => self.scene.push_clip_layer(
                clip.fill,
                Affine::IDENTITY,
                &self.project(clip.transform, &clip.clip),
            ),
            RenderCommand::PushMaskLayer(mask) => self.scene.push_mask_layer(
                mask.fill,
                mask.mode,
                Affine::IDENTITY,
                &self.project(mask.transform, &mask.clip),
            ),
            RenderCommand::PopLayer => self.scene.pop_layer(),
            RenderCommand::Stroke(stroke) => {
                let outline = kurbo::stroke(
                    &stroke.shape,
                    &stroke.style,
                    &StrokeOpts::default(),
                    TOLERANCE,
                );
                self.fill(
                    Fill::NonZero,
                    stroke.transform,
                    &stroke.brush,
                    stroke.brush_transform,
                    &outline,
                    stroke.anti_aliasing,
                );
            }
            RenderCommand::Fill(fill) => self.fill(
                fill.fill,
                fill.transform,
                &fill.brush,
                fill.brush_transform,
                &fill.shape,
                fill.anti_aliasing,
            ),
            RenderCommand::GlyphRun(run) => self.draw_glyphs(run),
            RenderCommand::BoxShadow(shadow) => self.draw_box_shadow(shadow),
        }
    }

    fn project(&self, transform: Affine, shape: &BezPath) -> BezPath {
        (self.projection * transform).project_path(shape)
    }

    fn fill(
        &mut self,
        fill: Fill,
        transform: Affine,
        brush: &Paint,
        brush_transform: Option<Affine>,
        shape: &BezPath,
        anti_aliasing: AntiAliasing,
    ) {
        let shape = self.project(transform, shape);
        if shape.elements().is_empty() {
            return;
        }
        if matches!(brush, Paint::Solid(_) | Paint::Resource(_)) {
            self.scene
                .fill(fill, Affine::IDENTITY, brush, None, &shape, anti_aliasing);
            return;
        }
        let area = shape.bounding_box().intersect(self.viewport).expand();
        if area.is_zero_area() {
            return;
        }
        let brush_projection =
            self.projection * (transform * brush_transform.unwrap_or(Affine::IDENTITY));
        let Some(unproject) = brush_projection.inverse() else {
            return;
        };
        self.scene.push_clip_layer(fill, Affine::IDENTITY, &shape);
        let mut tiles = vec![area];
        while let Some(tile) = tiles.pop() {
            let affine = unproject
                .project(tile.center())
                .and_then(|center| brush_projection.affine_at(center));
            let fits =
                affine.is_some_and(|affine| Self::tile_fits(tile, brush, affine, &unproject));
            if !fits && tile.width().max(tile.height()) > MIN_TILE {
                tiles.extend(Self::split(tile));
                continue;
            }
            if let Some(affine) = affine {
                self.scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    brush,
                    Some(affine),
                    &tile,
                    AntiAliasing::Enabled,
                );
            }
        }
        self.scene.pop_layer();
    }

    /// Whether painting `brush` under `affine` puts it where the projection does, at every
    /// corner of the tile. A linear gradient fits when each corner's color is off by less
    /// than [`COLOR_ERROR`] or its place along the gradient by less than [`GRADIENT_ERROR`].
    fn tile_fits(tile: Rect, brush: &Paint, affine: Affine, unproject: &Projection) -> bool {
        let inverse = affine.inverse();
        let corners = [
            Point::new(tile.x0, tile.y0),
            Point::new(tile.x1, tile.y0),
            Point::new(tile.x0, tile.y1),
            Point::new(tile.x1, tile.y1),
        ];
        let Some(exact) = corners
            .map(|corner| unproject.project(corner))
            .into_iter()
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let linear = match brush {
            Paint::Gradient(gradient) => match &gradient.kind {
                GradientKind::Linear(line) => Some((gradient, line)),
                _ => None,
            },
            _ => None,
        };
        let Some((gradient, line)) = linear else {
            return corners
                .iter()
                .zip(&exact)
                .all(|(corner, exact)| (affine * *exact - *corner).hypot() <= IMAGE_ERROR);
        };
        let axis = line.end - line.start;
        let along = |point: Point| (point - line.start).dot(axis) / axis.hypot2();
        let (low, high) = exact
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), point| {
                (low.min(along(*point)), high.max(along(*point)))
            });
        let steepest = Self::steepest(gradient, low, high);
        corners.iter().zip(&exact).all(|(corner, exact)| {
            let error = (along(*exact) - along(inverse * *corner)).abs();
            error <= GRADIENT_ERROR || error * steepest <= COLOR_ERROR
        })
    }

    /// The fastest a gradient's premultiplied color changes per unit along it, between the
    /// places `low` and `high`.
    fn steepest(gradient: &Gradient, low: f64, high: f64) -> f64 {
        let (low, high) = match gradient.extend {
            Extend::Pad => (low.clamp(0.0, 1.0), high.clamp(0.0, 1.0)),
            _ => (0.0, 1.0),
        };
        gradient
            .stops
            .windows(2)
            .filter(|pair| f64::from(pair[1].offset) >= low && f64::from(pair[0].offset) <= high)
            .map(|pair| {
                let [from, to] = [pair[0], pair[1]]
                    .map(|stop| stop.color.to_alpha_color::<Srgb>().premultiply().components);
                let change = from
                    .iter()
                    .zip(to)
                    .map(|(from, to)| (to - from).abs())
                    .fold(0.0f32, f32::max);
                f64::from(change) / f64::from(pair[1].offset - pair[0].offset)
            })
            .fold(0.0, f64::max)
    }

    /// Halve the longer side of a tile, on a whole pixel so that no seam shows.
    fn split(tile: Rect) -> [Rect; 2] {
        let center = tile.center().floor();
        if tile.width() > tile.height() {
            [
                Rect::new(tile.x0, tile.y0, center.x, tile.y1),
                Rect::new(center.x, tile.y0, tile.x1, tile.y1),
            ]
        } else {
            [
                Rect::new(tile.x0, tile.y0, tile.x1, center.y),
                Rect::new(tile.x0, center.y, tile.x1, tile.y1),
            ]
        }
    }

    fn draw_glyphs(&mut self, run: GlyphRunCommand) {
        let font = FontRef::from_index(run.font_data.data.as_ref(), run.font_data.index).ok();
        let outlines = font.as_ref().map(|font| font.outline_glyphs());
        let coords: Vec<_> = run
            .normalized_coords
            .iter()
            .map(|coord| NormalizedCoord::from_bits(*coord))
            .collect();
        let glyph_transform = run.glyph_transform.unwrap_or(Affine::IDENTITY);

        let mut path = BezPath::new();
        let mut bitmaps = Vec::new();
        for glyph in &run.glyphs {
            let outline = outlines
                .as_ref()
                .and_then(|outlines| outlines.get(GlyphId::new(glyph.id)));
            let Some(outline) = outline else {
                bitmaps.push(*glyph);
                continue;
            };
            let place = Affine::translate((glyph.x as f64, glyph.y as f64)) * glyph_transform;
            path.extend(place * GlyphPath::draw(&outline, run.font_size, &coords));
        }

        let brush = match &run.brush {
            Paint::Solid(color) => Paint::Solid(color.multiply_alpha(run.brush_alpha)),
            brush => brush.clone(),
        };
        let (fill, path) = match &run.style {
            Style::Fill(fill) => (*fill, path),
            Style::Stroke(stroke) => (Fill::NonZero, Self::outline(&path, stroke)),
        };
        self.fill(fill, run.transform, &brush, None, &path, run.anti_aliasing);
        for glyph in bitmaps {
            self.draw_bitmap_glyph(&run, glyph);
        }
    }

    fn outline(path: &BezPath, stroke: &Stroke) -> BezPath {
        kurbo::stroke(path, stroke, &StrokeOpts::default(), TOLERANCE)
    }

    fn draw_bitmap_glyph(&mut self, run: &GlyphRunCommand, glyph: Glyph) {
        let place = Point::new(glyph.x as f64, glyph.y as f64);
        let Some(transform) = (self.projection * run.transform).affine_at(place) else {
            return;
        };
        self.scene.draw_glyphs(
            &run.font_data,
            run.font_size,
            run.pixel_snap,
            &run.normalized_coords,
            run.embolden,
            &run.style,
            &run.brush,
            run.brush_alpha,
            transform,
            run.glyph_transform,
            std::iter::once(glyph),
            run.anti_aliasing,
        );
    }

    fn draw_box_shadow(&mut self, shadow: BoxShadowCommand) {
        let center = shadow.box_shape.bounding_box().center();
        let Some(transform) = (self.projection * shadow.transform).affine_at(center) else {
            return;
        };
        self.scene.draw_box_shadow(
            transform,
            &shadow.box_shape,
            shadow.offset,
            shadow.spread,
            shadow.std_dev,
            shadow.color,
            shadow.kind,
        );
    }
}

/// Collects a glyph outline as a path, in the y-down space glyph runs are placed in.
#[derive(Default)]
struct GlyphPath(BezPath);

impl GlyphPath {
    fn draw(outline: &OutlineGlyph<'_>, font_size: f32, coords: &[NormalizedCoord]) -> BezPath {
        let mut path = Self::default();
        let settings = DrawSettings::unhinted(Size::new(font_size), LocationRef::new(coords));
        match outline.draw(settings, &mut path) {
            Ok(_) => path.0,
            Err(_) => BezPath::new(),
        }
    }

    fn point(x: f32, y: f32) -> Point {
        Point::new(x as f64, -y as f64)
    }
}

impl OutlinePen for GlyphPath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(Self::point(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(Self::point(x, y));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0.quad_to(Self::point(cx, cy), Self::point(x, y));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.curve_to(
            Self::point(cx0, cy0),
            Self::point(cx1, cy1),
            Self::point(x, y),
        );
    }

    fn close(&mut self) {
        self.0.close_path();
    }
}
