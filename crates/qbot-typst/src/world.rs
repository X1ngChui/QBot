//! What a source can reach while it is compiled: itself, the standard library and the bundled
//! fonts. There is no other file, no package, no network and no clock.

use std::sync::LazyLock;

use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime, Duration, Regex, Smart};
use typst::layout::{Abs, Length, Margin, PageElem};
use typst::syntax::{FileId, Source};
use typst::text::{Covers, Font, FontBook, FontFamily, FontList, TextElem, TextSize};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};

/// The width text wraps at. With [`TEXT_SIZE`] a line holds about 30 Chinese characters, and
/// the picture, shown as wide as a phone's screen, keeps its text near the size of chat text.
pub(crate) const PAGE_WIDTH: f64 = 360.0;
const TEXT_SIZE: f64 = 12.0;

/// Chinese and Latin text alike, in every weight (a variable font).
const TEXT_FONT: &str = "Noto Sans SC";
const APOSTROPHE_FONT: &str = "Libertinus Serif";
static NOTO_SANS_SC: &[u8] = include_bytes!("../fonts/NotoSansSC-VF.otf");

struct Fonts {
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
}

/// Typst's own fonts (its math, code and serif faces) and ours.
static FONTS: LazyLock<Fonts> = LazyLock::new(|| {
    let fonts: Vec<Font> = std::iter::once(NOTO_SANS_SC)
        .chain(typst_assets::fonts())
        .filter_map(|data| Font::new(Bytes::new(data), 0))
        .collect();
    Fonts {
        book: LazyHash::new(FontBook::from_fonts(&fonts)),
        fonts,
    }
});

pub(crate) struct OneSource {
    library: LazyHash<Library>,
    main: Source,
}

impl OneSource {
    /// `source` with our page setup as the defaults it starts from. They are set as styles, not
    /// as text before the source, so a diagnostic's line is the source's own.
    pub(crate) fn new(source: &str) -> Self {
        let mut library = Library::default();
        let page = &mut library.styles;
        page.set(
            PageElem::width,
            Smart::Custom(Length::from(Abs::pt(PAGE_WIDTH))),
        );
        page.set(PageElem::height, Smart::Auto);
        page.set(
            PageElem::margin,
            Smart::Custom(Margin::splat(Some(Smart::Custom(Abs::zero().into())))),
        );
        page.set(TextElem::size, TextSize(Abs::pt(TEXT_SIZE).into()));
        page.set(
            TextElem::font,
            FontList(vec![apostrophes(), FontFamily::new(TEXT_FONT)]),
        );
        Self {
            library: LazyHash::new(library),
            main: Source::detached(source),
        }
    }

    pub(crate) fn text(&self) -> &Source {
        &self.main
    }
}

/// The Chinese font draws an apostrophe as wide as a Chinese character, which breaks English words
/// apart, so that one character comes from another font.
fn apostrophes() -> FontFamily {
    let covers = Regex::new("\u{2019}").ok().map(Covers::Regex);
    FontFamily::with_coverage(APOSTROPHE_FONT, covers)
}

impl World for OneSource {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &FONTS.book
    }

    fn main(&self) -> FileId {
        self.main.id()
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() {
            Ok(self.main.clone())
        } else {
            Err(FileError::AccessDenied)
        }
    }

    fn file(&self, _: FileId) -> FileResult<Bytes> {
        Err(FileError::AccessDenied)
    }

    fn font(&self, index: usize) -> Option<Font> {
        FONTS.fonts.get(index).cloned()
    }

    fn today(&self, _: Option<Duration>) -> Option<Datetime> {
        None
    }
}
