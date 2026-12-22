//! File types by extension.

use std::path::Path;

pub fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// The list comes from a library and not from Windows, which often has .js as
/// plain text. Browsers then refuse to run it.
pub fn for_path(path: &Path) -> String {
    let known = mime_guess::from_path(path).first_or_octet_stream();
    match known.essence_str() {
        "text/x-vcard" => "text/vcard; charset=utf-8".into(),
        // Browsers save these to disk unless they are called plain text.
        kind if kind == "text/markdown" || kind.starts_with("text/x-") => "text/plain; charset=utf-8".into(),
        // Pages, styles and scripts can name their own encoding.
        kind @ ("text/html" | "text/css" | "text/javascript" | "text/xml") => kind.into(),
        "application/javascript" => "text/javascript".into(),
        kind if kind.starts_with("text/") => format!("{kind}; charset=utf-8"),
        kind => kind.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_types_that_browsers_are_strict_about() {
        for (name, kind) in [
            ("a.js", "text/javascript"),
            ("a.MJS", "text/javascript"),
            ("a.css", "text/css"),
            ("a.html", "text/html"),
            ("a.json", "application/json"),
            ("a.wasm", "application/wasm"),
            ("a.svg", "image/svg+xml"),
            ("a.webp", "image/webp"),
            ("a.avif", "image/avif"),
            ("a.woff2", "font/woff2"),
            ("a.webmanifest", "application/manifest+json"),
            ("a.mp4", "video/mp4"),
            ("a.pdf", "application/pdf"),
            ("a.txt", "text/plain; charset=utf-8"),
            ("a.md", "text/plain; charset=utf-8"),
            ("a.ics", "text/calendar; charset=utf-8"),
            ("a.vcf", "text/vcard; charset=utf-8"),
            ("a.apk", "application/vnd.android.package-archive"),
            ("a.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            ("a.unknown", "application/octet-stream"),
            ("noending", "application/octet-stream"),
        ] {
            assert_eq!(for_path(Path::new(name)), kind, "{name}");
        }
    }
}
