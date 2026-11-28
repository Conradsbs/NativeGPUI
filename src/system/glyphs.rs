//! An app's own drawings in place of SF Symbols.
//!
//! Every place the framework would load a symbol by name asks [`glyph`] first, so an app that
//! calls [`use_glyphs`] once at launch swaps its whole icon set without touching a call site.

use std::sync::OnceLock;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{AnyThread, Message};
use objc2_app_kit::{NSColor, NSCompositingOperation, NSImage, NSRectFillUsingOperation};
use objc2_foundation::{NSData, NSRect, NSSize, NSString};

/// Maps an SF Symbol name to the SVG drawn in its place, or `None` to keep the symbol.
pub type Glyphs = fn(&str) -> Option<&'static str>;

static GLYPHS: OnceLock<Glyphs> = OnceLock::new();

/// Draws `lookup(name)` wherever a symbol called `name` would be drawn. Call once, before the
/// first window; later calls are ignored.
///
/// The SVGs are drawn as templates on a 24-unit grid: their colour is ignored, and an outline's
/// `stroke-width="2"` follows the weight it is asked for.
pub fn use_glyphs(lookup: Glyphs) {
    let _ = GLYPHS.set(lookup);
}

pub fn glyph_svg(name: &str) -> Option<&'static str> {
    GLYPHS.get()?(name)
}

/// The square a glyph fills beside a symbol of `points`: a symbol overhangs its point size.
pub fn glyph_side(points: f64) -> f64 {
    (points * 1.3).round()
}

/// A menu or button image's size when nothing configures it, as a 13pt symbol stands there.
pub const UNCONFIGURED_POINTS: f64 = 12.5;

/// `weight` is an `NSFontWeight` (-1 to 1, regular is 0).
fn weighted(svg: &str, weight: f64) -> String {
    let stroke = (1.75 + weight * 2.).clamp(1.25, 3.);
    svg.replace("stroke-width=\"2\"", &format!("stroke-width=\"{stroke:.2}\""))
}

/// The drawing standing in for symbol `name` at `points`, a template unless `color` is given.
/// `None` when the app draws no glyph for that name.
pub fn glyph(
    name: &str,
    points: f64,
    weight: f64,
    color: Option<&NSColor>,
) -> Option<Retained<NSImage>> {
    let svg = weighted(glyph_svg(name)?, weight);
    let source = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(svg.as_bytes()))?;
    let side = glyph_side(points);
    source.setSize(NSSize::new(side, side));
    let Some(color) = color else {
        source.setTemplate(true);
        return Some(source);
    };
    // Drawn on demand so a dynamic colour resolves in the appearance it is drawn in.
    let color = color.retain();
    let draw = RcBlock::new(move |rect: NSRect| -> Bool {
        source.drawInRect(rect);
        color.set();
        NSRectFillUsingOperation(rect, NSCompositingOperation::SourceAtop);
        Bool::YES
    });
    Some(NSImage::imageWithSize_flipped_drawingHandler(
        NSSize::new(side, side),
        false,
        &draw,
    ))
}

/// The app's glyph for `name` at the unconfigured size, else the system symbol.
pub fn symbol_or_glyph(name: &str, description: Option<&str>) -> Option<Retained<NSImage>> {
    let description = description.map(NSString::from_str);
    if let Some(image) = glyph(name, UNCONFIGURED_POINTS, 0., None) {
        image.setAccessibilityDescription(description.as_deref());
        return Some(image);
    }
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        description.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const RING: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/></svg>"#;

    fn ring(name: &str) -> Option<&'static str> {
        (name == "test.ring").then_some(RING)
    }

    #[test]
    fn a_named_glyph_replaces_the_symbol_at_its_size() {
        use_glyphs(ring);
        let image = glyph("test.ring", 13., 0., None).expect("the app's drawing");
        assert!(image.isTemplate());
        assert_eq!(image.size(), NSSize::new(17., 17.));
        assert!(glyph("folder", 13., 0., None).is_none(), "unnamed ones stay symbols");
        let tinted = glyph("test.ring", 20., 0., Some(&NSColor::systemRedColor())).unwrap();
        assert!(!tinted.isTemplate());
        assert_eq!(tinted.size(), NSSize::new(26., 26.));
        let plain = symbol_or_glyph("test.ring", Some("Ring")).unwrap();
        assert_eq!(plain.size(), NSSize::new(16., 16.));
        assert!(symbol_or_glyph("folder", None).is_some());
    }

    #[test]
    fn weight_moves_only_the_stroke() {
        assert!(weighted(RING, 0.).contains("stroke-width=\"1.75\""));
        assert!(weighted(RING, 0.3).contains("stroke-width=\"2.35\""));
        assert_eq!(weighted("<path fill=\"x\"/>", 0.4), "<path fill=\"x\"/>");
    }

    #[test]
    fn an_svg_draws_to_pixels() {
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(RING.as_bytes()));
        let image = image.expect("AppKit reads SVG");
        assert_eq!(image.size(), NSSize::new(24., 24.));
    }
}
