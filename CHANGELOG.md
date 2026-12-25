# Changelog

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
