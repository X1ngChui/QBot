//! From a source to a PNG, in this process.

use qbot_tools::{Diagnostic, TypesetError};
use typst::WorldExt;
use typst::diag::SourceDiagnostic;
use typst::foundations::Smart;
use typst::layout::{Abs, Frame, FrameItem, Point, Rect, Size, Transform};
use typst::utils::{Numeric, Scalar};
use typst::visualize::Color;
use typst_layout::PagedDocument;
use typst_render::RenderOptions;

use crate::world::OneSource;

/// White space around what was drawn.
const MARGIN: f64 = 12.0;
/// Sharp on a phone, which has about three pixels to a point.
const PIXELS_PER_POINT: f64 = 3.0;
/// The largest picture, without its margin. A phone shows a picture as wide as its screen, so a
/// wider one has text too small to read, and a taller one is more scrolling than a chat message
/// should ask for. Checked before anything is rasterized, they also bound the pixels.
const MAX_WIDTH: f64 = 480.0;
const MAX_HEIGHT: f64 = 1200.0;

/// The most errors one call reports, and the characters of each message or hint. A source that is
/// wrong throughout, or that panics with a text it built, would otherwise fill the model's context.
const MAX_DIAGNOSTICS: usize = 10;
const MAX_MESSAGE: usize = 300;

/// Compile `source` and draw it, cut to what it draws. It can take any time and memory: call it
/// only in the drawing process (see `child`).
pub fn draw(source: &str) -> Result<Vec<u8>, TypesetError> {
    let world = OneSource::new(source);
    let document = typst::compile::<PagedDocument>(&world)
        .output
        .map_err(|errors| {
            TypesetError::Source(
                errors
                    .iter()
                    .take(MAX_DIAGNOSTICS)
                    .map(|e| diagnostic(&world, e))
                    .collect(),
            )
        })?;
    let [page] = document.pages() else {
        return Err(TypesetError::Pages(document.pages().len()));
    };
    // Ink drawn for another background would not show on ours.
    if matches!(&page.fill, Smart::Custom(Some(fill)) if *fill != Color::WHITE.into()) {
        return Err(TypesetError::Background);
    }
    let mut ink = None;
    add_ink(&page.frame, Transform::identity(), None, &mut ink);
    let ink = ink.ok_or(TypesetError::Blank)?;
    let size = ink.size();
    if size.x.to_pt() > MAX_WIDTH || size.y.to_pt() > MAX_HEIGHT {
        return Err(TypesetError::TooLarge {
            width: size.x.to_pt().ceil() as u32,
            height: size.y.to_pt().ceil() as u32,
            max_width: MAX_WIDTH as u32,
            max_height: MAX_HEIGHT as u32,
        });
    }
    let margin = Point::splat(Abs::pt(MARGIN));
    let mut frame = Frame::hard(Size::new(size.x + 2.0 * margin.x, size.y + 2.0 * margin.y));
    frame.push_frame(margin - ink.min, page.frame.clone());
    let mut picture = page.clone();
    picture.frame = frame;
    picture.fill = Smart::Custom(Some(Color::WHITE.into()));
    let options = RenderOptions {
        pixel_per_pt: Scalar::new(PIXELS_PER_POINT),
        render_bleed: false,
    };
    typst_render::render(&picture, &options)
        .encode_png()
        .map_err(|e| TypesetError::Unavailable(e.to_string()))
}

fn diagnostic(world: &OneSource, error: &SourceDiagnostic) -> Diagnostic {
    let line = world
        .range(error.span)
        .and_then(|range| world.text().lines().byte_to_line(range.start))
        .map(|line| line + 1);
    Diagnostic {
        line,
        message: cut(&error.message),
        hints: error.hints.iter().map(|h| cut(&h.v)).collect(),
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_MESSAGE) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_owned(),
    }
}

/// Grow `ink` by the box around everything `frame` draws, placed by `at` and cut to `clip`.
fn add_ink(frame: &Frame, at: Transform, clip: Option<Rect>, ink: &mut Option<Rect>) {
    for (pos, item) in frame.items() {
        let here = at.pre_concat(Transform::translate(pos.x, pos.y));
        let drawn = match item {
            FrameItem::Group(group) => {
                let inner = here.pre_concat(group.transform);
                let clip = match &group.clip {
                    Some(curve) => {
                        let own = placed(curve.bbox(None), inner);
                        match clip {
                            Some(outer) => intersection(own, outer),
                            None => Some(own),
                        }
                        .map(Some)
                    }
                    None => Some(clip),
                };
                // Nothing of a group shows where its clips do not meet.
                if let Some(clip) = clip {
                    add_ink(&group.frame, inner, clip, ink);
                }
                continue;
            }
            FrameItem::Text(text) => text.bbox(),
            FrameItem::Shape(shape, _) => shape.bbox(true),
            FrameItem::Image(_, size, _) => Rect::from_pos_size(Point::zero(), *size),
            FrameItem::Link(..) | FrameItem::Tag(_) => continue,
        };
        // Text of spaces alone has no box.
        if !drawn.min.is_finite() || !drawn.max.is_finite() {
            continue;
        }
        let drawn = placed(drawn, here);
        let Some(drawn) = clip.map_or(Some(drawn), |clip| intersection(drawn, clip)) else {
            continue;
        };
        *ink = Some(match ink {
            Some(all) => Rect::new(all.min.min(drawn.min), all.max.max(drawn.max)),
            None => drawn,
        });
    }
}

/// The box around `rect` after `at`.
fn placed(rect: Rect, at: Transform) -> Rect {
    let corners = [
        rect.min,
        rect.max,
        Point::new(rect.min.x, rect.max.y),
        Point::new(rect.max.x, rect.min.y),
    ]
    .map(|corner| corner.transform_inf(at));
    let [first, rest @ ..] = corners;
    rest.iter().fold(Rect::new(first, first), |all, corner| {
        Rect::new(all.min.min(*corner), all.max.max(*corner))
    })
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let both = Rect::new(a.min.max(b.min), a.max.min(b.max));
    (both.min.x <= both.max.x && both.min.y <= both.max.y).then_some(both)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The size in pixels a PNG says it has.
    fn size(png: &[u8]) -> (u32, u32) {
        assert!(png.starts_with(b"\x89PNG"));
        let at = |i: usize| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
        (at(16), at(20))
    }

    fn errors(source: &str) -> Vec<Diagnostic> {
        match draw(source) {
            Err(TypesetError::Source(errors)) => errors,
            other => panic!("{source}: {other:?}"),
        }
    }

    #[test]
    fn a_picture_is_as_large_as_what_it_shows() {
        let short = size(&draw("$ x $").unwrap());
        let long = size(&draw("$ x = (a + b + c + d) / (e + f + g) $").unwrap());
        assert!(short.0 < long.0 && short.1 < long.1, "{short:?} {long:?}");
        // Text wraps at the page's width.
        let text = size(&draw(&"word ".repeat(200)).unwrap());
        let widest = ((crate::world::PAGE_WIDTH + 2.0 * MARGIN) * PIXELS_PER_POINT) as u32;
        assert!(text.0 <= widest + 1 && text.0 > widest * 9 / 10, "{text:?}");
    }

    #[test]
    fn chinese_renders_in_text_and_in_formulas() {
        // A glyph the fonts lack is drawn as the same empty box whatever the character is.
        for wrap in [("", ""), ("*", "*"), ("$ \"", "\" / t $"), ("`", "`")] {
            let one = draw(&format!("{}\u{4E00}{}", wrap.0, wrap.1)).unwrap();
            let other = draw(&format!("{}\u{9F98}{}", wrap.0, wrap.1)).unwrap();
            assert_ne!(one, other, "{wrap:?}");
        }
        let world = OneSource::new("\u{8DDD}\u{79BB} $ v = \"\u{8DDD}\u{79BB}\" / t $");
        let compiled = typst::compile::<PagedDocument>(&world);
        assert!(compiled.output.is_ok());
        assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
    }

    #[test]
    fn an_error_names_the_line_of_the_source_itself() {
        let found = errors("fine\n\n$ x + unknownname $\n#let y = )\n");
        assert_eq!(found[0].line, Some(4), "{found:?}");
        let found = errors("fine\n\n$ x + unknownname $");
        assert_eq!(found[0].line, Some(3));
        assert!(found[0].message.contains("unknown variable"), "{found:?}");
        assert!(!found[0].hints.is_empty());
        // A text the source builds itself is cut.
        let found = errors("#panic(\"a\" * 100000)");
        assert!(found[0].message.chars().count() <= MAX_MESSAGE + 3);
    }

    #[test]
    fn a_source_reaches_no_file_and_no_package() {
        for source in [
            "#read(\"/etc/hostname\")",
            "#read(\"../Cargo.toml\")",
            "#image(\"/etc/hostname\")",
            "#include \"other.typ\"",
            "#import \"@preview/cetz:0.3.4\": canvas",
            "#import \"@local/x:0.1.0\"",
            "#csv(\"/run/secrets/text_api_key\")",
        ] {
            let found = errors(source);
            assert!(
                found[0].message.contains("access denied")
                    || found[0].message.contains("escape the project root"),
                "{source}: {found:?}"
            );
        }
    }

    #[test]
    fn what_cannot_be_one_readable_picture_is_an_error() {
        assert_eq!(draw("a #pagebreak() b"), Err(TypesetError::Pages(2)));
        assert_eq!(draw("  "), Err(TypesetError::Blank));
        assert_eq!(
            draw("#set page(fill: black)\n#text(fill: white)[x]"),
            Err(TypesetError::Background)
        );
        for source in [
            "#box(width: 900pt, height: 5pt, fill: red)",
            "#rect(width: 5pt, height: 5000pt, fill: red)",
            "#scale(100000000%)[x]",
        ] {
            assert!(
                matches!(draw(source), Err(TypesetError::TooLarge { .. })),
                "{source}"
            );
        }
    }

    #[test]
    fn every_example_the_model_is_given_works() {
        let reference = qbot_wording::TYPST_REFERENCE;
        let examples: Vec<&str> = reference
            .split("```typst\n")
            .skip(1)
            .map(|rest| rest.split("\n```").next().unwrap())
            .collect();
        assert_eq!(examples.len(), reference.matches("```").count() / 2);
        for example in examples {
            let warnings = typst::compile::<PagedDocument>(&OneSource::new(example)).warnings;
            let picture = draw(example);
            assert!(picture.is_ok(), "{example}\n{picture:?}");
            assert!(warnings.is_empty(), "{example}\n{warnings:?}");
        }
    }
}
