# Changelog

## 0.5.1 - 2026-12-31

Update if you redact, check signatures or open files from people you do not know.

### Security
- **`covers_whole_document` could be true for a signed file with unsigned content** hidden next to the signature. It is now true only if everything except the signature itself is signed.
- Small files made for the purpose could take all memory or run practically forever: content that expands enormously, forms that draw each other many times, name trees with loops and oversized font tables. These are now limited. Pages with more than 64 MiB of content, or that draw millions of objects, give an error instead of a partial result.

### Fixed
- **Search and redaction missed words** whose letters are spaced so widely that a gap looked like a space. Narrow gaps now match with and without a space.

### Changed
- Reading, searching, redacting and replacing text and extracting images are 2 to 3 times faster on pages with much text.

### Added
- Ready-made downloads of the command-line tool for Windows, macOS and Linux.

## 0.5.0 - 2026-12-30

Every feature now runs over a large set of real PDFs, which uncovered the following.

### Added
- `PdfDocument::pages_with_unreadable_text`: pages where search may miss text. `rustpdf redact` warns about them.

### Changed
- Search treats straight and curly quotes, hyphens and dashes, and ligatures and their letters as equal.

### Fixed
- **Search and redaction missed text** that is rotated, spaced out with character spacing, or drawn with fonts that have their own character codes or no Unicode map. Redact again if this may apply to your files.
- Vertical text was placed as if it were horizontal, so redacting by area missed it.
- Merging lost pages or form fields of files that store these lists as separate objects.
- Streams with an empty filter list were read as empty.
- More glyph names are understood, for example of accented and Greek letters.

## 0.4.0 - 2026-12-30

### Added
- `PdfDocument::replace_text`: replace text in place.
- Images: `from_images`, `draw_image` and `page_images`, for JPEG and PNG (feature `png`, on by default).
- Attachments: `attachments`, `add_attachment` and `remove_attachments`. Merging keeps attachments.
- `PdfDocument::to_bytes_optimized`: smaller files, lossless by default.
- `insert_blank_page`, `crop_box` and `set_crop_box`.
- Commands `replace`, `crop`, `from-images`, `add-image`, `images`, `attach`, `attachments` and `compress`.

### Fixed
- **Redaction could leave removed content in the file.** Files redacted with 0.3.0 or earlier may be affected; redact the originals again if they were tagged, or had resources shared between pages:
  - text copies for screen readers (`/ActualText`, `/Alt`, `/E`) were kept;
  - images and form XObjects stayed in the file, undrawn, if their resource dictionary was inherited or shared with another page.

## 0.3.0 - 2026-12-25

### Added
- `rustpdf` command-line tool.
- `Font` and `PdfDocument::set_fallback_font`: form values and stamps in Greek, Cyrillic, Chinese, Japanese, Korean and more, with embedded font subsets.
- Partial redaction of gray and RGB JPEG images (feature `jpeg`, on by default).

### Changed
- Flattening a form value that cannot be drawn returns an error. It used to replace the characters with question marks.

## 0.2.0 - 2026-12-23

### Added
- AES-256 encryption, text stamps, bookmarks and metadata.
- Partial redaction of images; merging and splitting keep bookmarks.

### Changed
- Images touching a redaction area are no longer removed whole by default (see `RedactionOptions::remove_whole_images`).

### Fixed
- Search and redaction missed accented text in fonts with MacRomanEncoding.
- Redaction left page thumbnails and application data in the file.

## 0.1.0 - 2026-12-22

- Initial release.
