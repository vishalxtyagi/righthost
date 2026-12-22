//! The pages that RightHost makes itself.

use crate::text::escape_html;

pub const OWN: &str = "/__righthost__/";
pub const LIVE_SCRIPT: &str = include_str!("../assets/live.js");
pub const HUB_SCRIPT: &str = include_str!("../assets/hub.js");
const STYLE: &str = include_str!("../assets/style.css");

pub fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<main>\n{body}\n</main>\n</body>\n</html>\n",
        escape_html(title)
    )
}

pub fn message(title: &str, text: &str) -> String {
    page(title, &format!("<h1>{}</h1>\n<p>{}</p>", escape_html(title), escape_html(text)))
}

pub fn qr_svg(address: &str) -> Result<String, String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let code = QrCode::encode_text(address, QrCodeEcc::Low)
        .map_err(|_| "The address is too long for a QR code.".to_owned())?;
    let size = code.size() + 8; // Four light cells of margin on each side.
    let mut cells = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                cells.push_str(&format!("M{} {}h1v1h-1z", x + 4, y + 4));
            }
        }
    }
    Ok(format!(
        "<svg class=\"qr\" xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" \
         shape-rendering=\"crispEdges\" role=\"img\" aria-label=\"QR code\">\
         <path fill=\"#fff\" d=\"M0 0h{size}v{size}H0z\"/><path fill=\"#000\" d=\"{cells}\"/></svg>"
    ))
}

pub struct Row {
    pub name: String,
    pub link: String,
    pub note: String,
    /// A second link, such as a download.
    pub action: Option<(String, String)>,
}

pub fn rows(items: &[Row]) -> String {
    let mut out = String::from("<ul class=\"files\">");
    for item in items {
        let action = item.action.as_ref().map_or(String::new(), |(label, link)| {
            format!("<a class=\"button\" href=\"{}\">{}</a>", escape_html(link), escape_html(label))
        });
        out.push_str(&format!(
            "<li><a class=\"name\" href=\"{}\">{}</a><span>{}</span>{action}</li>",
            escape_html(&item.link),
            escape_html(&item.name),
            escape_html(&item.note),
        ));
    }
    out + "</ul>"
}
