//! An element transformed in three dimensions is flattened into the plane of its parent and
//! painted, and hit, where it is seen from.
//!
//! <https://drafts.csswg.org/css-transforms-2/#3d-transform-rendering>

use anyrender::render_to_buffer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::DocumentConfig;
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_paint::paint_scene;
use blitz_test_harness::Harness;
use blitz_traits::shell::{ColorScheme, Viewport};
use std::sync::Arc;

const SIZE: usize = 200;

struct Pixels(Vec<u8>);

impl Pixels {
    /// Renders `content` in a 200x200 white page.
    fn render(content: &str) -> Self {
        let html = format!(
            "<html><body style='margin:0; background:#fff; position:relative; \
             width:200px; height:200px; overflow:hidden'>{content}</body></html>"
        );
        let viewport = Viewport::new(SIZE as u32, SIZE as u32, 1.0, ColorScheme::Light);
        let mut document = HtmlDocument::from_html(
            &html,
            DocumentConfig {
                viewport: Some(viewport),
                html_parser_provider: Some(Arc::new(HtmlProvider) as _),
                ..Default::default()
            },
        );
        document.resolve_at_time_origin();
        Self(render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| {
                let size = SIZE as u32;
                paint_scene(scene, &mut document, 1.0, size, size, 0, 0)
            },
            SIZE as u32,
            SIZE as u32,
        ))
    }

    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * SIZE + x) * 4;
        [self.0[i], self.0[i + 1], self.0[i + 2]]
    }

    fn is_painted(&self, x: usize, y: usize) -> bool {
        self.at(x, y).iter().any(|channel| *channel < 128)
    }

    /// First and last painted row of a column.
    fn column(&self, x: usize) -> Option<(usize, usize)> {
        let rows = || (0..SIZE).filter(|y| self.is_painted(x, *y));
        rows().next().zip(rows().next_back())
    }

    /// First and last painted column of a row.
    fn row(&self, y: usize) -> Option<(usize, usize)> {
        let columns = || (0..SIZE).filter(|x| self.is_painted(*x, y));
        columns().next().zip(columns().next_back())
    }

    fn assert_near(actual: Option<(usize, usize)>, expected: (usize, usize)) {
        let (from, to) = actual.expect("nothing is painted");
        assert!(
            from.abs_diff(expected.0) <= 1 && to.abs_diff(expected.1) <= 1,
            "painted {from}..={to}, expected {expected:?}"
        );
    }
}

const BOX: &str = "position:absolute; left:50px; top:50px; width:100px; height:100px;";

fn turned_box(style: &str) -> Pixels {
    Pixels::render(&format!(
        "<div style='{BOX} background:#000; {style}'></div>"
    ))
}

#[test]
fn a_rotation_without_perspective_only_narrows() {
    let pixels = turned_box("transform: rotateY(60deg)");
    Pixels::assert_near(pixels.row(100), (75, 124));
    Pixels::assert_near(pixels.column(80), (50, 149));
    Pixels::assert_near(pixels.column(120), (50, 149));
}

/// With the left edge turned 30px away at a distance of 200px, it is seen at 200/230 of its
/// size, and the right edge at 200/170.
#[test]
fn perspective_enlarges_the_near_edge() {
    let pixels = turned_box("transform: perspective(200px) rotateY(-36.87deg)");
    Pixels::assert_near(pixels.row(100), (65, 146));
    Pixels::assert_near(pixels.column(66), (56, 143));
    Pixels::assert_near(pixels.column(145), (42, 157));
}

#[test]
fn the_perspective_property_applies_to_children() {
    let pixels = Pixels::render(&format!(
        "<div style='position:absolute; inset:0; perspective:200px'>\
         <div style='{BOX} background:#000; rotate: y -36.87deg'></div></div>"
    ));
    Pixels::assert_near(pixels.row(100), (65, 146));
    Pixels::assert_near(pixels.column(145), (42, 157));
}

/// Perspective compresses the far half of the box, so its midline is seen left of the middle of
/// its outline when the left half is farther.
#[test]
fn brushes_and_children_follow_the_projection() {
    let turn = "transform: perspective(200px) rotateY(-36.87deg)";
    let gradient = Pixels::render(&format!(
        "<div style='{BOX} {turn}; background:linear-gradient(90deg, #000, #fff)'></div>"
    ));
    let children = Pixels::render(&format!(
        "<div style='{BOX} {turn}'><div style='width:50px; height:100px; background:#000'></div></div>"
    ));
    Pixels::assert_near(gradient.row(100), (65, 100));
    Pixels::assert_near(children.row(100), (65, 99));
}

#[test]
fn text_is_projected() {
    let text = |transform: &str| {
        Pixels::render(&format!(
            "<div style='{BOX} font-size:100px; line-height:100px; color:#000; \
             transform:{transform}'>H</div>"
        ))
    };
    let flat = text("none").row(100).unwrap();
    let turned = text("perspective(200px) rotateY(60deg)").row(100).unwrap();
    assert!(turned.1 - turned.0 < flat.1 - flat.0);
}

#[test]
fn geometry_behind_the_viewer_is_clipped() {
    let pixels = turned_box("transform: perspective(40px) rotateY(-90deg) translateX(1px)");
    assert_eq!(pixels.column(20), None);
    let pixels = turned_box("transform: perspective(40px) translateZ(60px)");
    assert_eq!(pixels.row(100), None);
    let pixels = turned_box("transform: perspective(40px) rotateY(-80deg)");
    assert!(pixels.is_painted(120, 100));
}

#[test]
fn hits_follow_the_projection() {
    let harness = Harness::from_html(
        "<html><body style='margin:0'><div id='box' style='position:absolute; left:50px; \
         top:50px; width:100px; height:100px; \
         transform: perspective(200px) rotateY(-36.87deg)'>\
         <div id='left' style='width:50px; height:100px'></div></div></body></html>",
    );
    let hit = |x: f32, y: f32| harness.base().hit(x, y).map(|hit| hit.node_id);
    let (outer, left) = (harness.node("#box"), harness.node("#left"));
    assert_eq!(hit(70.0, 100.0), Some(left));
    assert_eq!(hit(140.0, 45.0), Some(outer));
    assert_ne!(hit(55.0, 100.0), Some(left));
    assert_ne!(hit(66.0, 52.0), Some(left));
}
