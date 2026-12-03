//! SVG → PNG with a draw.io diagram embedded.
//!
//! The SVG is rasterised with resvg using the same fonts as the app (Hack
//! and Ubuntu, bundled with egui), so the picture looks identical on any
//! machine. draw.io reads diagrams from a PNG `tEXt` chunk with the keyword
//! `mxfile` whose text is the URL-encoded XML; that chunk is inserted right
//! after the header chunk, before the image data, where draw.io looks.

use std::sync::{Arc, OnceLock};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, fontdb};

/// Upper bound for the rendered image, in pixels.
const MAX_PIXELS: f32 = 32_000_000.0;
/// Render at this scale when the image stays below `MAX_PIXELS`.
const SCALE: f32 = 2.0;

pub fn encode(svg: &str, diagram: &str) -> Result<Vec<u8>, String> {
    let options = usvg::Options {
        fontdb: fonts(),
        ..usvg::Options::default()
    };
    let tree =
        usvg::Tree::from_str(svg, &options).map_err(|e| format!("cannot read the SVG: {e}"))?;
    let size = tree.size();
    let scale = SCALE.min((MAX_PIXELS / (size.width() * size.height())).sqrt());
    let (width, height) = (
        (size.width() * scale).ceil() as u32,
        (size.height() * scale).ceil() as u32,
    );
    let mut pixmap = Pixmap::new(width.max(1), height.max(1)).ok_or("the image is too large")?;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap
        .encode_png()
        .map_err(|e| format!("cannot encode the PNG: {e}"))?;
    insert_text_chunk(&png, "mxfile", &url_encode(diagram))
}

/// The bundled fonts plus whatever the system has, loaded once.
fn fonts() -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_font_data(epaint_default_fonts::HACK_REGULAR.to_vec());
            db.load_font_data(epaint_default_fonts::UBUNTU_LIGHT.to_vec());
            db.load_system_fonts();
            db.set_monospace_family("Hack");
            db.set_sans_serif_family("Ubuntu");
            Arc::new(db)
        })
        .clone()
}

/// Inserts a `tEXt` chunk right after `IHDR`.
fn insert_text_chunk(png: &[u8], keyword: &str, text: &str) -> Result<Vec<u8>, String> {
    const SIGNATURE: usize = 8;
    if png.len() < SIGNATURE + 12 || &png[12..16] != b"IHDR" {
        return Err("unexpected PNG layout".into());
    }
    let header_length = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
    let after_header = SIGNATURE + 12 + header_length;
    let mut data = Vec::with_capacity(keyword.len() + 1 + text.len());
    data.extend_from_slice(keyword.as_bytes());
    data.push(0);
    data.extend_from_slice(text.as_bytes());

    let mut out = Vec::with_capacity(png.len() + data.len() + 12);
    out.extend_from_slice(&png[..after_header]);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut chunk = b"tEXt".to_vec();
    chunk.extend_from_slice(&data);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    out.extend_from_slice(&png[after_header..]);
    Ok(out)
}

/// Like JavaScript's `encodeURIComponent`, which draw.io decodes with.
fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3 / 2);
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_spec() {
        // CRC of the IEND chunk type, as found at the end of every PNG.
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn url_encoding_matches_javascript() {
        assert_eq!(
            url_encode("<a b=\"1\">λ</a>"),
            "%3Ca%20b%3D%221%22%3E%CE%BB%3C%2Fa%3E"
        );
    }

    #[test]
    fn embeds_the_diagram_after_the_header() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
        let png = encode(svg, "<mxfile/>").expect("encodes");
        assert_eq!(&png[1..4], b"PNG");
        let text_at = png
            .windows(4)
            .position(|w| w == b"tEXt")
            .expect("has a tEXt chunk");
        let idat_at = png
            .windows(4)
            .position(|w| w == b"IDAT")
            .expect("has image data");
        assert!(text_at < idat_at);
        assert!(png.windows(13).any(|w| w == b"mxfile\0%3Cmxf"));
    }
}
