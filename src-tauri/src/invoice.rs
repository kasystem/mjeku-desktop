use std::io::{BufWriter, Cursor};

use anyhow::{anyhow, Context};
use printpdf::path::{PaintMode, WindingOrder};
use printpdf::{
    BuiltinFont, Color, Image, ImageTransform, IndirectFontRef, Line, Mm, PdfDocument,
    PdfDocumentReference, PdfLayerReference, PdfPageIndex, Point, Polygon, Rgb,
};

// ─── Data structures ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct InvoiceLine {
    pub tooth: Option<String>,
    pub title: String,
    pub qty: f64,
    pub unit_price: f64,
    pub fiscal: bool,
    pub vat_code: String, // A | C | D | E
}

#[derive(Debug, Clone)]
pub struct InvoicePdfData {
    pub clinic_name: String,
    pub header_png: Option<Vec<u8>>,
    pub logo_png: Option<Vec<u8>>,
    pub invoice_id: String,
    pub date: Option<String>,
    pub client_name: String,
    pub client_code: Option<String>,
    pub client_dob: Option<String>,
    pub client_address: Option<String>,
    pub client_city: Option<String>,
    pub client_phone: Option<String>,
    pub client_email: Option<String>,
    pub notes: Option<String>,
    pub bank_account: Option<String>,
    pub lines: Vec<InvoiceLine>,
    pub total: f64,
    pub fiscal_total: f64,
    pub non_fiscal_total: f64,
}

/// Fundi i raportit dhe i recetës.
#[derive(Debug, Clone, Default)]
pub struct ClinicContact {
    pub phone: String,
    pub address: String,
    pub business_no: String,
    pub email: String,
}

#[derive(Debug, Clone)]
pub struct VisitPdfData {
    /// 2026-11-30 (pronari): "Raport mjekësor bëje A5 të lejuar" — "a5" e zvogëlon faqen A4 në A5 (e njëjta proporcion).
    pub page_format: String,
    pub clinic_name: String,
    pub header_png: Option<Vec<u8>>,
    pub logo_png: Option<Vec<u8>>,
    pub visit_id: String,
    pub protocol_no: Option<String>,
    pub client_personal_no: Option<String>,
    pub client_allergies: Option<String>,
    pub client_gender: Option<String>,
    pub doctor_title: Option<String>,
    pub doctor_specialty: Option<String>,
    pub doctor_phone: Option<String>,
    pub doctor_code: Option<String>,
    /// Vula + nënshkrimi (një foto), ose asgjë.
    pub marks_png: Option<Vec<u8>>,
    pub ekg: Option<String>,
    pub eho: Option<String>,
    /// 0.6.32: fotot e EHO-s që mjeku i shënoi "Printo" (bajtet e skedarit, deri në 4).
    pub eho_photos: Vec<Vec<u8>>,
    pub others: Option<String>,
    pub contact: ClinicContact,
    pub date: Option<String>,
    pub visit_time: Option<String>,
    pub status: String,
    pub doctor_name: Option<String>,
    pub client_name: String,
    pub client_code: Option<String>,
    pub client_dob: Option<String>,
    pub client_address: Option<String>,
    pub client_city: Option<String>,
    pub client_phone: Option<String>,
    pub client_email: Option<String>,
    pub notes: Option<String>,
    pub body_weight: Option<String>,
    pub body_weight_unit: Option<String>,
    pub body_height: Option<String>,
    pub body_height_unit: Option<String>,
    pub head_circumference: Option<String>,
    pub head_circumference_unit: Option<String>,
    pub body_temperature: Option<String>,
    pub body_temperature_unit: Option<String>,
    pub blood_oxygen: Option<String>,
    pub blood_oxygen_unit: Option<String>,
    pub glycemia: Option<String>,
    pub glycemia_unit: Option<String>,
    pub pulse: Option<String>,
    pub pulse_unit: Option<String>,
    pub bmi: Option<String>,
    pub blood_pressure_systolic: Option<String>,
    pub blood_pressure_diastolic: Option<String>,
    pub blood_pressure_unit: Option<String>,
    pub complaints: Option<String>,
    pub additional_notes: Option<String>,
    pub controls: Option<String>,
    pub remarks: Option<String>,
    pub analyses: Option<String>,
    pub advice: Option<String>,
    pub therapies: Option<String>,
    pub diagnosis: Option<String>,
    pub examinations: Option<String>,
    pub lines: Vec<InvoiceLine>,
    pub total: f64,
}

// ─── Layout constants (f32 — printpdf Mm(pub f32)) ───────────────────────────

const PAGE_W: f32 = 210.0;
const PAGE_H: f32 = 297.0;
const ML: f32 = 14.0; // left margin mm
const MR: f32 = 14.0; // right margin mm
const CR: f32 = PAGE_W - MR; // content right edge = 196 mm
const CW: f32 = CR - ML; // content width = 182 mm
const LH: f32 = 6.0; // standard line height mm

// Invoice table column edges (mm from page left)
const T_NR_R: f32 = 23.0;
const T_DESC_L: f32 = 25.0;
const T_QTY_R: f32 = 130.0;
const T_PRICE_R: f32 = 152.0;
const T_VAT_L: f32 = 154.0;
const T_VAT_R: f32 = 167.0;
const T_TOT_R: f32 = 196.0;

// ─── Colors — warm forest-green palette ──────────────────────────────────────

fn c_navy() -> Color {
    Color::Rgb(Rgb::new(0.12, 0.32, 0.22, None))
} // deep forest green
fn c_navy_mid() -> Color {
    Color::Rgb(Rgb::new(0.20, 0.45, 0.32, None))
} // medium green
fn c_navy_pale() -> Color {
    Color::Rgb(Rgb::new(0.75, 0.88, 0.80, None))
} // pale sage
fn c_white() -> Color {
    Color::Rgb(Rgb::new(1.00, 1.00, 1.00, None))
}
fn c_row_alt() -> Color {
    Color::Rgb(Rgb::new(0.98, 0.97, 0.94, None))
} // warm ivory
fn c_hdr_row() -> Color {
    Color::Rgb(Rgb::new(0.90, 0.94, 0.91, None))
} // light sage
fn c_total_box() -> Color {
    Color::Rgb(Rgb::new(0.94, 0.97, 0.95, None))
} // very pale sage
fn c_gray_mid() -> Color {
    Color::Rgb(Rgb::new(0.70, 0.70, 0.70, None))
}
fn c_gray_light() -> Color {
    Color::Rgb(Rgb::new(0.88, 0.88, 0.88, None))
}
fn c_gray_text() -> Color {
    Color::Rgb(Rgb::new(0.45, 0.45, 0.45, None))
}
fn c_label() -> Color {
    Color::Rgb(Rgb::new(0.40, 0.40, 0.40, None))
}
fn c_navy_text() -> Color {
    Color::Rgb(Rgb::new(0.08, 0.25, 0.17, None))
} // dark forest green

// ─── Utility helpers ──────────────────────────────────────────────────────────

fn money(n: f64) -> String {
    if !n.is_finite() {
        return "0.00".to_string();
    }
    format!("{:.2}", n)
}

fn vat_rate_for(code: &str) -> f64 {
    match code.trim().to_uppercase().as_str() {
        "D" => 0.08,
        "E" => 0.18,
        _ => 0.0,
    }
}

fn vat_included(gross: f64, rate: f64) -> f64 {
    if rate <= 0.0 {
        return 0.0;
    }
    gross - (gross / (1.0 + rate))
}

fn clamp_text(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut out = String::new();
    for ch in t.chars().take(max.saturating_sub(3)) {
        out.push(ch);
    }
    out.push_str("...");
    out
}

/// Rough text width in mm (monospace approximation).
fn est_w(text: &str, size_pt: f32) -> f32 {
    text.chars().count() as f32 * size_pt * 0.17
}

/// Kosovo date: "2026-06-27" → "27.06.2026"
fn fmt_date(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s == "-" {
        return "-".to_string();
    }
    let date = s.split(|c: char| c == 'T' || c == ' ').next().unwrap_or(s);
    let p: Vec<&str> = date.split('-').collect();
    if p.len() == 3 && p[0].len() == 4 {
        return format!("{}.{}.{}", p[2], p[1], p[0]);
    }
    s.to_string()
}

fn opt(v: &Option<String>) -> &str {
    v.as_deref().map(str::trim).unwrap_or("")
}

// ─── Drawing primitives ───────────────────────────────────────────────────────

fn fill_rect(layer: &PdfLayerReference, x: f32, y_bot: f32, w: f32, h: f32, color: Color) {
    layer.save_graphics_state();
    layer.set_fill_color(color.clone());
    layer.set_outline_color(color);
    layer.set_outline_thickness(0.0_f32);
    layer.add_polygon(Polygon {
        rings: vec![vec![
            (Point::new(Mm(x), Mm(y_bot)), false),
            (Point::new(Mm(x + w), Mm(y_bot)), false),
            (Point::new(Mm(x + w), Mm(y_bot + h)), false),
            (Point::new(Mm(x), Mm(y_bot + h)), false),
        ]],
        mode: PaintMode::Fill,
        winding_order: WindingOrder::NonZero,
    });
    layer.restore_graphics_state();
}

fn hline(layer: &PdfLayerReference, x1: f32, x2: f32, y: f32, thickness: f32, color: Color) {
    layer.save_graphics_state();
    layer.set_outline_color(color);
    layer.set_outline_thickness(thickness);
    layer.add_line(Line {
        points: vec![
            (Point::new(Mm(x1), Mm(y)), false),
            (Point::new(Mm(x2), Mm(y)), false),
        ],
        is_closed: false,
    });
    layer.restore_graphics_state();
}

fn txt_l(layer: &PdfLayerReference, font: &IndirectFontRef, x: f32, y: f32, text: &str, sz: f32) {
    if !text.is_empty() {
        layer.use_text(text.to_string(), sz, Mm(x), Mm(y), font);
    }
}

fn txt_r(layer: &PdfLayerReference, font: &IndirectFontRef, x_r: f32, y: f32, text: &str, sz: f32) {
    if !text.is_empty() {
        let x = (x_r - est_w(text, sz)).max(ML);
        layer.use_text(text.to_string(), sz, Mm(x), Mm(y), font);
    }
}

fn txt_c(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    xl: f32,
    xr: f32,
    y: f32,
    text: &str,
    sz: f32,
) {
    if !text.is_empty() {
        let x = (xl + (xr - xl - est_w(text, sz)) / 2.0).max(xl);
        layer.use_text(text.to_string(), sz, Mm(x), Mm(y), font);
    }
}

fn ctxt_l(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    x: f32,
    y: f32,
    text: &str,
    sz: f32,
    color: Color,
) {
    layer.save_graphics_state();
    layer.set_fill_color(color);
    txt_l(layer, font, x, y, text, sz);
    layer.restore_graphics_state();
}

fn ctxt_r(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    x_r: f32,
    y: f32,
    text: &str,
    sz: f32,
    color: Color,
) {
    layer.save_graphics_state();
    layer.set_fill_color(color);
    txt_r(layer, font, x_r, y, text, sz);
    layer.restore_graphics_state();
}

fn ctxt_c(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    xl: f32,
    xr: f32,
    y: f32,
    text: &str,
    sz: f32,
    color: Color,
) {
    layer.save_graphics_state();
    layer.set_fill_color(color);
    txt_c(layer, font, xl, xr, y, text, sz);
    layer.restore_graphics_state();
}

// ─── Page overflow guard ──────────────────────────────────────────────────────

fn check_y(
    doc: &PdfDocumentReference,
    cur_page: &mut PdfPageIndex,
    layer: &mut PdfLayerReference,
    y: &mut f32,
    needed: f32,
) {
    if *y < needed + 20.0 {
        let (p, l) = doc.add_page(Mm(PAGE_W), Mm(PAGE_H), "Layer");
        *cur_page = p;
        *layer = doc.get_page(p).get_layer(l);
        *y = PAGE_H - 14.0;
    }
}

// ─── PNG placement helper ─────────────────────────────────────────────────────

fn place_png(layer: &PdfLayerReference, bytes: &[u8], x: f32, y_bot: f32, max_w: f32, max_h: f32) {
    let mut cur = Cursor::new(bytes);
    let decoder = match printpdf::image_crate::codecs::png::PngDecoder::new(&mut cur) {
        Ok(d) => d,
        Err(_) => return,
    };
    let img = match Image::try_from(decoder) {
        Ok(i) => i,
        Err(_) => return,
    };
    let w_px = img.image.width.0 as f32;
    let h_px = img.image.height.0 as f32;
    if w_px == 0.0 || h_px == 0.0 {
        return;
    }
    let mut dw = max_w;
    let mut dh = max_w * (h_px / w_px);
    if dh > max_h {
        dh = max_h;
        dw = max_h * (w_px / h_px);
    }
    let cx = x + (max_w - dw) / 2.0;
    let dpi = 300.0_f32;
    img.add_to_layer(
        layer.clone(),
        ImageTransform {
            translate_x: Some(Mm(cx)),
            translate_y: Some(Mm(y_bot)),
            rotate: None,
            scale_x: Some(dw * dpi / (w_px * 25.4)),
            scale_y: Some(dh * dpi / (h_px * 25.4)),
            dpi: Some(dpi),
        },
    );
}

// ─── Shared header renderer ───────────────────────────────────────────────────

fn render_header(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    font_b: &IndirectFontRef,
    title: &str,
    subtitle: &str,
    meta_line1: &str,
    meta_line2: &str,
    header_png: Option<&[u8]>,
    logo_png: Option<&[u8]>,
) -> f32 {
    if let Some(bytes) = header_png {
        let mut cur = Cursor::new(bytes);
        if let Ok(decoder) = printpdf::image_crate::codecs::png::PngDecoder::new(&mut cur) {
            if let Ok(img) = Image::try_from(decoder) {
                let w_px = img.image.width.0 as f32;
                let h_px = img.image.height.0 as f32;
                if w_px > 0.0 && h_px > 0.0 {
                    let aw = CW;
                    let nat_h = aw * (h_px / w_px);
                    let max_h = 55.0_f32;
                    let (dw, dh) = if nat_h <= max_h {
                        (aw, nat_h)
                    } else {
                        (max_h * (w_px / h_px), max_h)
                    };
                    let lx = ML + (aw - dw) / 2.0;
                    let img_y = PAGE_H - 10.0 - dh;
                    let dpi = 300.0_f32;
                    img.add_to_layer(
                        layer.clone(),
                        ImageTransform {
                            translate_x: Some(Mm(lx)),
                            translate_y: Some(Mm(img_y)),
                            rotate: None,
                            scale_x: Some(dw * dpi / (w_px * 25.4)),
                            scale_y: Some(dh * dpi / (h_px * 25.4)),
                            dpi: Some(dpi),
                        },
                    );
                    let bar_y = img_y - 10.0;
                    fill_rect(layer, 0.0, bar_y, PAGE_W, 10.0, c_navy());
                    ctxt_l(layer, font_b, ML + 2.0, bar_y + 3.0, title, 11.0, c_white());
                    ctxt_r(
                        layer,
                        font,
                        CR - 2.0,
                        bar_y + 6.0,
                        meta_line1,
                        8.0,
                        c_white(),
                    );
                    ctxt_r(
                        layer,
                        font,
                        CR - 2.0,
                        bar_y + 2.0,
                        meta_line2,
                        8.0,
                        c_white(),
                    );
                    hline(layer, 0.0, PAGE_W, bar_y, 1.5, c_navy_mid());
                    return bar_y - 6.0;
                }
            }
        }
    }

    // Solid navy header block
    let hdr_h = 25.0_f32;
    let hdr_bot = PAGE_H - hdr_h;

    fill_rect(layer, 0.0, hdr_bot, PAGE_W, hdr_h, c_navy());

    if let Some(lb) = logo_png {
        place_png(layer, lb, CR - 28.0, hdr_bot + 2.5, 26.0, 18.0);
    }

    ctxt_l(
        layer,
        font_b,
        ML + 2.0,
        hdr_bot + 16.0,
        title,
        16.0,
        c_white(),
    );
    if !subtitle.is_empty() {
        ctxt_l(
            layer,
            font,
            ML + 2.0,
            hdr_bot + 9.0,
            subtitle,
            8.5,
            c_navy_pale(),
        );
    }
    ctxt_r(
        layer,
        font_b,
        CR - 2.0,
        hdr_bot + 16.5,
        meta_line1,
        9.0,
        c_white(),
    );
    ctxt_r(
        layer,
        font,
        CR - 2.0,
        hdr_bot + 9.0,
        meta_line2,
        8.5,
        c_white(),
    );

    hline(layer, 0.0, PAGE_W, hdr_bot, 1.5, c_navy_mid());

    hdr_bot - 6.0
}

// ─── Label + value row helper ─────────────────────────────────────────────────

fn info_row(
    layer: &PdfLayerReference,
    font: &IndirectFontRef,
    x: f32,
    y: f32,
    label: &str,
    value: &str,
    lw: f32,
) {
    ctxt_l(layer, font, x, y, &format!("{}:", label), 8.5, c_label());
    txt_l(layer, font, x + lw, y, value, 8.5);
}

// ─── Invoice PDF ──────────────────────────────────────────────────────────────

pub fn render_invoice_pdf(data: &InvoicePdfData) -> anyhow::Result<Vec<u8>> {
    let (doc, page1, layer1) = PdfDocument::new("Fature", Mm(PAGE_W), Mm(PAGE_H), "Layer 1");
    let font = doc
        .add_builtin_font(BuiltinFont::Helvetica)
        .context("font")?;
    let font_b = doc
        .add_builtin_font(BuiltinFont::HelveticaBold)
        .context("font bold")?;

    let mut page = page1;
    let mut layer = doc.get_page(page).get_layer(layer1);

    let date_str = fmt_date(opt(&data.date));
    let id_disp = clamp_text(&data.invoice_id, 16);

    let mut y = render_header(
        &layer,
        &font,
        &font_b,
        "FATURE",
        &data.clinic_name,
        &format!("Nr. {}", id_disp),
        &format!("Data: {}", date_str),
        data.header_png.as_deref(),
        data.logo_png.as_deref(),
    );

    // ── Two-column info section ────────────────────────────────────────────
    let mid = ML + CW * 0.52;

    ctxt_l(
        &layer,
        &font_b,
        ML,
        y,
        "Te dhenat e pacientit",
        9.5,
        c_navy_text(),
    );
    ctxt_l(
        &layer,
        &font_b,
        mid,
        y,
        "Detajet e fatures",
        9.5,
        c_navy_text(),
    );
    y -= LH;

    let mut left_y = y;
    let mut right_y = y;

    // Left: patient info
    {
        let addr = opt(&data.client_address);
        let city = opt(&data.client_city);
        let combined = if addr.is_empty() {
            city.to_string()
        } else if city.is_empty() {
            addr.to_string()
        } else {
            format!("{}, {}", addr, city)
        };
        if !combined.is_empty() {
            info_row(
                &layer,
                &font,
                ML,
                left_y,
                "Adresa",
                &clamp_text(&combined, 34),
                17.0,
            );
            left_y -= LH - 0.5;
        }
    }
    for (label, value) in &[
        ("Emri", data.client_name.as_str()),
        ("Kodi", opt(&data.client_code)),
        ("Lindje", &fmt_date(opt(&data.client_dob))),
        ("Tel", opt(&data.client_phone)),
        ("Email", opt(&data.client_email)),
    ] {
        if value.is_empty() || *value == "-" {
            continue;
        }
        info_row(&layer, &font, ML, left_y, label, value, 17.0);
        left_y -= LH - 0.5;
    }
    if !opt(&data.notes).is_empty() {
        info_row(
            &layer,
            &font,
            ML,
            left_y,
            "Shenime",
            &clamp_text(opt(&data.notes), 32),
            17.0,
        );
        left_y -= LH - 0.5;
    }

    // Right: invoice meta
    for (label, value) in &[
        ("Nr. Fatures", id_disp.as_str()),
        ("Data", date_str.as_str()),
        ("Klinika", data.clinic_name.as_str()),
    ] {
        info_row(&layer, &font, mid, right_y, label, value, 23.0);
        right_y -= LH - 0.5;
    }

    y = left_y.min(right_y) - 5.0;

    // Navy divider
    hline(&layer, ML, CR, y, 1.2, c_navy());
    y -= 8.0;

    // ── Table header row ───────────────────────────────────────────────────
    let row_h = 7.5_f32;
    fill_rect(&layer, ML, y, CW, row_h, c_hdr_row());
    hline(&layer, ML, CR, y + row_h, 0.5, c_gray_mid());

    let th_y = y + 2.2;
    ctxt_r(&layer, &font_b, T_NR_R, th_y, "Nr", 8.5, c_navy_text());
    ctxt_l(
        &layer,
        &font_b,
        T_DESC_L,
        th_y,
        "Sherbimi / Pershkrimi",
        8.5,
        c_navy_text(),
    );
    ctxt_r(&layer, &font_b, T_QTY_R, th_y, "Sasia", 8.5, c_navy_text());
    ctxt_r(
        &layer,
        &font_b,
        T_PRICE_R,
        th_y,
        "Cmimi",
        8.5,
        c_navy_text(),
    );
    ctxt_c(
        &layer,
        &font_b,
        T_VAT_L,
        T_VAT_R,
        th_y,
        "TVSH",
        8.5,
        c_navy_text(),
    );
    ctxt_r(&layer, &font_b, T_TOT_R, th_y, "Totali", 8.5, c_navy_text());

    y -= 1.5;

    // ── Table rows ─────────────────────────────────────────────────────────
    let mut subtotal = 0.0_f64;
    let mut vat8 = 0.0_f64;
    let mut vat18 = 0.0_f64;

    if data.lines.is_empty() {
        check_y(&doc, &mut page, &mut layer, &mut y, LH + 4.0);
        y -= LH;
        ctxt_l(
            &layer,
            &font,
            T_DESC_L,
            y,
            "(pa procedura)",
            9.0,
            c_gray_text(),
        );
        y -= 2.0;
    } else {
        for (idx, ln) in data.lines.iter().enumerate() {
            check_y(&doc, &mut page, &mut layer, &mut y, LH + 4.0);
            y -= LH;

            let tooth = ln.tooth.as_deref().unwrap_or("").trim();
            let desc = if tooth.is_empty() {
                clamp_text(&ln.title, 50)
            } else {
                clamp_text(&format!("Dh.{} - {}", tooth, ln.title), 50)
            };
            let vat_code = ln.vat_code.trim().to_uppercase();
            let sub = ln.qty * ln.unit_price;
            subtotal += sub;
            let rate = vat_rate_for(&vat_code);
            let vat = vat_included(sub, rate);
            if (rate - 0.08).abs() < 1e-7 {
                vat8 += vat;
            }
            if (rate - 0.18).abs() < 1e-7 {
                vat18 += vat;
            }

            if idx % 2 == 1 {
                fill_rect(&layer, ML, y - 1.5, CW, LH, c_row_alt());
            }

            txt_r(&layer, &font, T_NR_R, y, &(idx + 1).to_string(), 9.0);
            txt_l(&layer, &font, T_DESC_L, y, &desc, 9.0);
            txt_r(&layer, &font, T_QTY_R, y, &money(ln.qty), 9.0);
            txt_r(&layer, &font, T_PRICE_R, y, &money(ln.unit_price), 9.0);
            txt_c(&layer, &font, T_VAT_L, T_VAT_R, y, &vat_code, 9.0);
            txt_r(
                &layer,
                &font,
                T_TOT_R,
                y,
                &format!("{} EUR", money(sub)),
                9.0,
            );

            hline(&layer, ML, CR, y - 2.0, 0.2, c_gray_light());
        }
    }

    y -= 5.0;
    check_y(&doc, &mut page, &mut layer, &mut y, 45.0);

    // ── Totals section ─────────────────────────────────────────────────────
    hline(&layer, ML, CR, y, 1.2, c_navy());
    y -= LH + 1.0;

    if vat8 > 0.0 {
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            "TVSH 8% e perfshire:",
            8.5,
            c_gray_text(),
        );
        ctxt_r(
            &layer,
            &font,
            CR,
            y,
            &format!("{} EUR", money(vat8)),
            8.5,
            c_gray_text(),
        );
        y -= LH - 0.5;
    }
    if vat18 > 0.0 {
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            "TVSH 18% e perfshire:",
            8.5,
            c_gray_text(),
        );
        ctxt_r(
            &layer,
            &font,
            CR,
            y,
            &format!("{} EUR", money(vat18)),
            8.5,
            c_gray_text(),
        );
        y -= LH - 0.5;
    }
    if vat8 > 0.0 || vat18 > 0.0 {
        let net = subtotal - vat8 - vat18;
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            "Nentotali (pa TVSH):",
            8.5,
            c_gray_text(),
        );
        ctxt_r(
            &layer,
            &font,
            CR,
            y,
            &format!("{} EUR", money(net)),
            8.5,
            c_gray_text(),
        );
        y -= 3.0;
        hline(&layer, ML, CR, y, 0.4, c_gray_mid());
        y -= 3.0;
    }

    // Total highlight box
    let box_h = 11.0_f32;
    fill_rect(&layer, ML, y - box_h + 3.5, CW, box_h, c_navy());
    ctxt_l(
        &layer,
        &font_b,
        ML + 4.0,
        y - box_h + 7.0,
        "TOTALI PER PAGESE",
        10.5,
        c_white(),
    );
    ctxt_r(
        &layer,
        &font_b,
        CR - 4.0,
        y - box_h + 6.5,
        &format!("{} EUR", money(data.total)),
        12.5,
        c_white(),
    );
    y -= box_h + 2.0;

    // Fiscal/non-fiscal note
    if data.fiscal_total > 0.0 && data.non_fiscal_total > 0.0 {
        check_y(&doc, &mut page, &mut layer, &mut y, LH + 2.0);
        y -= LH;
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            &format!(
                "Fiskal: {} EUR    |    Jo-fiskal: {} EUR",
                money(data.fiscal_total),
                money(data.non_fiscal_total)
            ),
            8.0,
            c_gray_text(),
        );
    }

    // Bank account / payment info
    if let Some(ref ba) = data.bank_account {
        let ba = ba.trim();
        if !ba.is_empty() {
            check_y(&doc, &mut page, &mut layer, &mut y, LH + 2.0);
            y -= LH;
            ctxt_l(&layer, &font_b, ML, y, "Xhirollogaria:", 8.5, c_label());
            ctxt_l(&layer, &font, ML + 29.0, y, ba, 8.5, c_gray_text());
        }
    }

    // ── Footer ─────────────────────────────────────────────────────────────
    hline(&layer, ML, CR, 17.5, 0.4, c_gray_light());
    ctxt_c(
        &layer,
        &font,
        ML,
        CR,
        12.0,
        &format!(
            "Mjeku  |  {}  |  PROGRAMERI MJEKU  www.programeri.net",
            date_str
        ),
        7.5,
        c_gray_text(),
    );

    save_pdf(doc)
}

// ─── Visit PDF ────────────────────────────────────────────────────────────────

/// Gjerësia e përafërt (mm) e Helvetica-s sipas shkronjës; pak mbi realen që teksti të mos dalë nga faqja.
fn text_w(text: &str, size_pt: f32) -> f32 {
    let em: f32 = text
        .chars()
        .map(|ch| match ch {
            'i' | 'l' | 'j' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.28,
            ' ' | 't' | 'f' | 'r' | '(' | ')' | '/' | '-' => 0.34,
            'm' | 'w' | 'M' | 'W' | '%' | '@' => 0.90,
            ch if ch.is_uppercase() => 0.72,
            _ => 0.56,
        })
        .sum();
    em * size_pt * 0.3528
}

/// Thyen tekstin në rreshta që zënë `width` mm; fjalët shumë të gjata priten.
fn wrap_text(text: &str, width: f32, size_pt: f32) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut line = String::new();
        for word in raw.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if text_w(&candidate, size_pt) <= width {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for ch in word.chars() {
                if !line.is_empty() && text_w(&format!("{line}{ch}"), size_pt) > width {
                    out.push(std::mem::take(&mut line));
                }
                line.push(ch);
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

fn vline(layer: &PdfLayerReference, x: f32, y1: f32, y2: f32, thickness: f32, color: Color) {
    layer.save_graphics_state();
    layer.set_outline_color(color);
    layer.set_outline_thickness(thickness);
    layer.add_line(Line {
        points: vec![(Point::new(Mm(x), Mm(y1)), false), (Point::new(Mm(x), Mm(y2)), false)],
        is_closed: false,
    });
    layer.restore_graphics_state();
}

/// Dy ngjyrat kryesore të logos (të errësuara aq sa teksti të lexohet në të bardhë). Pa logo ngjyrash: e gjelbra e Mjekut.
fn brand_colors(png: Option<&[u8]>) -> ([f32; 3], [f32; 3]) {
    let fallback = ([0.08, 0.25, 0.17], [0.40, 0.55, 0.48]);
    let Some(img) = png.and_then(|b| printpdf::image_crate::load_from_memory(b).ok()) else { return fallback };
    let img = img.to_rgba8();
    let step = ((img.width() as usize * img.height() as usize) / 40_000).max(1);
    // 12 kova sipas nuancës; e bardha, e zeza dhe e hirta nuk numërohen.
    let mut sum = [[0.0f64; 4]; 12];
    for px in img.pixels().step_by(step) {
        let [r, g, b, a] = px.0;
        if a < 128 {
            continue;
        }
        let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        if max < 0.2 || d / max < 0.35 {
            continue;
        }
        let h = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
        let k = (((h * 2.0) + 0.5) as usize) % 12;
        for (i, v) in [r, g, b, 1.0].iter().enumerate() {
            sum[k][i] += v;
        }
    }
    let mut order: Vec<usize> = (0..12).filter(|&k| sum[k][3] > 0.0).collect();
    order.sort_by(|&a, &b| sum[b][3].total_cmp(&sum[a][3]));
    let Some(&first) = order.first() else { return fallback };
    let total: f64 = sum.iter().map(|x| x[3]).sum();
    let pick = |k: usize| -> [f32; 3] {
        let mut rgb = [0, 1, 2].map(|i| (sum[k][i] / sum[k][3]) as f32);
        let lum = |c: &[f32; 3]| 0.2126 * c[0].powf(2.2) + 0.7152 * c[1].powf(2.2) + 0.0722 * c[2].powf(2.2);
        while lum(&rgb) > 0.16 {
            rgb = rgb.map(|v| v * 0.95);
        }
        rgb
    };
    let second = order.iter().skip(1).copied().find(|&k| sum[k][3] > total * 0.1 && (k as i32 - first as i32).rem_euclid(12).min((first as i32 - k as i32).rem_euclid(12)) > 1);
    // E kuqja mbetet theks: titujt marrin ngjyrën tjetër, që alergjia të dallohet.
    let (a, b) = (pick(first), second.map(pick).unwrap_or(pick(first)));
    let red = |c: &[f32; 3]| c[0] > c[1] * 1.8 && c[0] > c[2] * 1.8;
    if red(&a) && second.is_some() { (b, a) } else { (a, b) }
}

fn rgb(c: [f32; 3]) -> Color {
    Color::Rgb(Rgb::new(c[0], c[1], c[2], None))
}

fn tint(c: [f32; 3], k: f32) -> Color {
    rgb(c.map(|v| 1.0 - (1.0 - v) * k))
}

/// PNG me sfond të tejdukshëm → sfond i bardhë (përndryshe del i zi në disa printerë).
fn flatten_png(bytes: &[u8]) -> Vec<u8> {
    let Ok(img) = printpdf::image_crate::load_from_memory(bytes) else { return bytes.to_vec() };
    if !img.color().has_alpha() {
        return bytes.to_vec();
    }
    let mut img = img.to_rgba8();
    for px in img.pixels_mut() {
        let a = px.0[3] as u32;
        for i in 0..3 {
            px.0[i] = ((px.0[i] as u32 * a + 255 * (255 - a)) / 255) as u8;
        }
        px.0[3] = 255;
    }
    let rgb = printpdf::image_crate::DynamicImage::ImageRgba8(img).to_rgb8();
    let mut out = Cursor::new(Vec::new());
    match printpdf::image_crate::DynamicImage::ImageRgb8(rgb).write_to(&mut out, printpdf::image_crate::ImageFormat::Png) {
        Ok(()) => out.into_inner(),
        Err(_) => bytes.to_vec(),
    }
}

/// Foto JPEG/PNG → imazh RGB për PDF, e zvogëluar në 1200 px që raporti të mbetet i lehtë.
fn photo_image(bytes: &[u8]) -> Option<Image> {
    let img = printpdf::image_crate::load_from_memory(bytes).ok()?;
    let img = if img.width() > 1200 || img.height() > 1200 { img.thumbnail(1200, 1200) } else { img };
    let rgb = printpdf::image_crate::DynamicImage::ImageRgb8(img.to_rgb8());
    Some(Image::from_dynamic_image(&rgb))
}

/// Madhësia në mm që e mban proporcionin brenda kutisë max_w × max_h.
fn fit_size(img: &Image, max_w: f32, max_h: f32) -> (f32, f32) {
    let w = img.image.width.0 as f32;
    let h = img.image.height.0 as f32;
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    let mut dw = max_w;
    let mut dh = max_w * h / w;
    if dh > max_h {
        dh = max_h;
        dw = max_h * w / h;
    }
    (dw, dh)
}

fn with_unit(v: &Option<String>, u: &Option<String>) -> String {
    match (opt(v), opt(u)) {
        ("", _) => String::new(),
        (v, "") => v.to_string(),
        (v, u) => format!("{v} {u}"),
    }
}

pub fn render_visit_pdf(data: &VisitPdfData) -> anyhow::Result<Vec<u8>> {
    // Pamja sipas formularëve të poliklinikave (pronari 2026-12-03): të dhënat e pacientit, tabela e parametrave
    // (edhe EKG / Tjera / Alergjia), seksionet majtas-djathtas, nënshkrimi i mjekut dhe kontakti i klinikës.
    let a5 = data.page_format.trim().eq_ignore_ascii_case("a5");
    let (page_w, page_h) = if a5 { (148.0, 210.0) } else { (PAGE_W, PAGE_H) };
    let (doc, page1, layer1) = PdfDocument::new("Vizite", Mm(page_w), Mm(page_h), "Layer 1");
    let font = doc.add_builtin_font(BuiltinFont::Helvetica).context("font")?;
    let font_b = doc.add_builtin_font(BuiltinFont::HelveticaBold).context("font bold")?;
    let mut layer = doc.get_page(page1).get_layer(layer1);
    // A4 → A5: e gjithë faqja zvogëlohet njëlloj (148/210), pa ndryshuar paraqitjen.
    let scale = |l: &PdfLayerReference| {
        if a5 {
            l.set_ctm(printpdf::CurTransMat::Scale(148.0 / 210.0, 148.0 / 210.0));
        }
    };
    scale(&layer);
    const BOTTOM: f32 = 30.0;
    let logo = data.logo_png.as_deref().map(flatten_png);
    let header = data.header_png.as_deref().map(flatten_png);
    let (c1, c2) = brand_colors(logo.as_deref().or(header.as_deref()));
    let footer = |l: &PdfLayerReference| {
        fill_rect(l, ML, 19.0, CW * 0.7, 0.9, rgb(c1));
        fill_rect(l, ML + CW * 0.7, 19.0, CW * 0.3, 0.9, rgb(c2));
        let parts = [&data.contact.phone, &data.contact.address, &data.contact.email]
            .iter()
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("   |   ");
        ctxt_l(l, &font, ML, 13.5, &clamp_text(&parts, 100), 8.5, c_gray_text());
    };
    let turn = |layer: &mut PdfLayerReference, y: &mut f32, needed: f32| {
        if *y - needed < BOTTOM {
            let (p, l) = doc.add_page(Mm(page_w), Mm(page_h), "Layer");
            *layer = doc.get_page(p).get_layer(l);
            scale(layer);
            footer(layer);
            *y = PAGE_H - 18.0;
        }
    };
    footer(&layer);

    // ── Koka: logoja majtas, klinika djathtas ──────────────────────────────
    let mut y = PAGE_H - 12.0;
    if let Some(bytes) = &header {
        place_png(&layer, bytes, ML, y - 40.0, CW, 40.0);
        y -= 44.0;
    } else {
        let logo_w = if logo.is_some() { 66.0 } else { 0.0 };
        if let Some(bytes) = &logo {
            place_png(&layer, bytes, ML, y - 30.0, logo_w, 30.0);
        }
        let tx = ML + if logo.is_some() { logo_w + 8.0 } else { 0.0 };
        let mut ty = y - 8.0;
        for line in wrap_text(&data.clinic_name, CR - tx, 16.0).iter().take(2) {
            ctxt_l(&layer, &font_b, tx, ty, line, 16.0, rgb(c1));
            ty -= 7.0;
        }
        let nui = if data.contact.business_no.is_empty() { String::new() } else { format!("NUI {}", data.contact.business_no) };
        for line in [&data.contact.address, &data.contact.phone, &nui] {
            if !line.is_empty() {
                ctxt_l(&layer, &font, tx, ty, &clamp_text(line, 60), 9.0, c_gray_text());
                ty -= 4.8;
            }
        }
        y = if logo.is_some() { (y - 32.0).min(ty) } else { ty - 1.0 };
    }
    fill_rect(&layer, ML, y, CW * 0.7, 1.4, rgb(c1));
    fill_rect(&layer, ML + CW * 0.7, y, CW * 0.3, 1.4, rgb(c2));
    y -= 10.0;
    let title = "RAPORT SPECIALISTIK";
    ctxt_l(&layer, &font_b, ML, y, title, 14.0, rgb(c1));
    let proto = opt(&data.protocol_no);
    if !proto.is_empty() {
        let t = format!("Nr. i protokollit: {proto}");
        txt_l(&layer, &font_b, CR - text_w(&t, 10.0), y, &t, 10.0);
    }
    y -= 10.0;

    // ── Pacienti ───────────────────────────────────────────────────────────
    let mid = ML + CW * 0.58;
    let dob = fmt_date(opt(&data.client_dob));
    let address = [opt(&data.client_address), opt(&data.client_city)]
        .iter()
        .filter(|x| !x.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let date = {
        let d = fmt_date(opt(&data.date));
        match opt(&data.visit_time) {
            "" => d,
            t => format!("{d}  {t}"),
        }
    };
    let right: Vec<(&str, String)> = vec![
        ("Data e vizites", date),
        ("Gjinia", opt(&data.client_gender).to_string()),
        ("Telefoni", opt(&data.client_phone).to_string()),
        ("ID", opt(&data.client_code).to_string()),
    ];
    let mut left: Vec<(&str, String)> = vec![("Emri dhe mbiemri", data.client_name.clone())];
    if !opt(&data.client_personal_no).is_empty() {
        left.push(("Numri personal", opt(&data.client_personal_no).to_string()));
    }
    left.extend([
        ("Datelindja", if dob == "-" { String::new() } else { dob }),
        ("Adresa", address),
    ]);
    let top = y;
    let put = |x: f32, width: f32, rows: &[(&str, String)]| -> f32 {
        let mut yy = top;
        for (label, value) in rows {
            let label = format!("{label}:");
            let lw = text_w(&label, 9.5) + 2.5;
            ctxt_l(&layer, &font_b, x, yy, &label, 9.5, rgb(c1));
            for (i, t) in wrap_text(value, width - lw, 9.5).iter().enumerate() {
                if i > 0 {
                    yy -= 4.5;
                }
                txt_l(&layer, &font, x + lw, yy, t, 9.5);
            }
            yy -= 6.0;
        }
        yy
    };
    let ly = put(ML, mid - ML - 4.0, &left);
    let ry = put(mid, CR - mid, &right);
    y = ly.min(ry) + 2.0;
    y -= 1.0;

    // ── Parametrat: tabela gjithmonë e plotë; teksti i gjatë thyhet brenda kutisë ──
    let bp = match (opt(&data.blood_pressure_systolic), opt(&data.blood_pressure_diastolic)) {
        ("", "") => String::new(),
        (s, d) => format!(
            "{}/{} {}",
            if s.is_empty() { "-" } else { s },
            if d.is_empty() { "-" } else { d },
            opt(&data.blood_pressure_unit)
        ),
    };
    let grid: [[(&str, String); 3]; 4] = [
        [
            ("Pesha", with_unit(&data.body_weight, &data.body_weight_unit)),
            ("Gjatesia", with_unit(&data.body_height, &data.body_height_unit)),
            ("Perimetri i kokes", with_unit(&data.head_circumference, &data.head_circumference_unit)),
        ],
        [
            ("Pulsi", with_unit(&data.pulse, &data.pulse_unit)),
            ("Glicemia", with_unit(&data.glycemia, &data.glycemia_unit)),
            ("Oksigjeni ne gjak", with_unit(&data.blood_oxygen, &data.blood_oxygen_unit)),
        ],
        [
            ("Temperatura", with_unit(&data.body_temperature, &data.body_temperature_unit)),
            ("Indeksi i mases trupore", opt(&data.bmi).to_string()),
            ("Tensioni arterial", bp),
        ],
        [
            ("EKG", opt(&data.ekg).to_string()),
            ("Tjera", opt(&data.others).to_string()),
            ("Alergjia", opt(&data.client_allergies).to_string()),
        ],
    ];
    let cw3 = CW / 3.0;
    // EKG/Tjera shumë të gjata dalin si seksion i plotë; alergjia kurrë nuk pritet.
    let mut long_notes: Vec<(&str, String)> = Vec::new();
    for row in &grid {
        let mut cells: Vec<Vec<String>> = Vec::new();
        for (label, value) in row {
            let mut lines = wrap_text(&format!("{label}: {value}"), cw3 - 4.0, 8.5);
            if lines.len() > 4 && matches!(*label, "EKG" | "Tjera") {
                long_notes.push((*label, value.clone()));
                lines = vec![format!("{label}: shih me poshte")];
            }
            cells.push(lines);
        }
        let n = cells.iter().map(|x| x.len()).max().unwrap_or(1).max(1);
        let h = n as f32 * 4.2 + 2.2;
        turn(&mut layer, &mut y, h);
        fill_rect(&layer, ML, y - h, CW, h, tint(c1, 0.07));
        hline(&layer, ML, CR, y, 0.5, c_gray_mid());
        hline(&layer, ML, CR, y - h, 0.5, c_gray_mid());
        for i in 0..4 {
            vline(&layer, ML + cw3 * i as f32, y, y - h, 0.5, c_gray_mid());
        }
        for (i, lines) in cells.iter().enumerate() {
            let alert = row[i].0 == "Alergjia" && !row[i].1.is_empty();
            if alert {
                fill_rect(&layer, ML + cw3 * i as f32 + 0.3, y - h + 0.3, cw3 - 0.6, h - 0.6, rgb([1.0, 0.88, 0.87]));
            }
            for (j, t) in lines.iter().enumerate() {
                let x = ML + cw3 * i as f32 + 2.0;
                let yy = y - 4.4 - j as f32 * 4.2;
                if alert {
                    ctxt_l(&layer, &font_b, x, yy, t, 8.5, rgb([0.70, 0.05, 0.05]));
                } else {
                    txt_l(&layer, &font, x, yy, t, 8.5);
                }
            }
        }
        y -= h;
    }
    y -= 9.0;

    // ── Titulli + seksionet ────────────────────────────────────────────────
    let mut sections: Vec<(&str, &str)> = vec![
        ("Ankesat", opt(&data.complaints)),
        ("Ekzaminimet", opt(&data.examinations)),
    ];
    for (l, t) in &long_notes {
        sections.push((*l, t.as_str()));
    }
    sections.extend([
        ("EHO", opt(&data.eho)),
        ("Diagnozat", opt(&data.diagnosis)),
        ("Terapia", opt(&data.therapies)),
        ("Keshillat", opt(&data.advice)),
        ("Analizat dhe ekzaminimet", opt(&data.analyses)),
        ("Kontrollat", opt(&data.controls)),
        ("Verejtjet", opt(&data.remarks)),
        ("Shenime shtese", opt(&data.additional_notes)),
        ("Shenime", opt(&data.notes)),
    ]);
    let lx = ML + 2.0;
    let tx = ML + 36.0;
    for (label, text) in sections.into_iter().filter(|(_, t)| !t.is_empty()) {
        let labels = wrap_text(label, 32.0, 10.0);
        let lines = wrap_text(text, CR - tx, 10.0);
        turn(&mut layer, &mut y, (labels.len().max(2) as f32) * 5.0);
        let start = y;
        for (i, t) in labels.iter().enumerate() {
            ctxt_l(&layer, &font_b, lx, start - i as f32 * 5.0, t, 10.0, rgb(c1));
        }
        for t in &lines {
            turn(&mut layer, &mut y, 5.0);
            txt_l(&layer, &font, tx, y, t, 10.0);
            y -= 5.0;
        }
        if lines.len() < labels.len() {
            y = start - labels.len() as f32 * 5.0;
        }
        hline(&layer, ML, CR, y + 1.6, 0.3, c_gray_light());
        y -= 4.0;
    }

    // ── Fotot e EHO-s (opsionale, vetëm ato me "Printo") ───────────────────
    let photos: Vec<Image> = data.eho_photos.iter().filter_map(|b| photo_image(b)).collect();
    if !photos.is_empty() {
        turn(&mut layer, &mut y, 8.0);
        ctxt_l(&layer, &font_b, lx, y, "Fotot e EHO-s", 10.0, rgb(c1));
        y -= 4.0;
        let gap = 4.0_f32;
        let cell_w = (CW - gap) / 2.0;
        let max_h = 62.0_f32;
        let mut rest = photos.into_iter();
        while let Some(first) = rest.next() {
            let pair: Vec<Image> = std::iter::once(first).chain(rest.next()).collect();
            let row_h = pair.iter().map(|img| fit_size(img, cell_w, max_h).1).fold(0.0_f32, f32::max);
            turn(&mut layer, &mut y, row_h + 4.0);
            for (i, img) in pair.into_iter().enumerate() {
                let (dw, dh) = fit_size(&img, cell_w, max_h);
                let x = ML + i as f32 * (cell_w + gap) + (cell_w - dw) / 2.0;
                let w_px = img.image.width.0 as f32;
                let h_px = img.image.height.0 as f32;
                let dpi = 300.0_f32;
                img.add_to_layer(
                    layer.clone(),
                    ImageTransform {
                        translate_x: Some(Mm(x)),
                        translate_y: Some(Mm(y - dh)),
                        rotate: None,
                        scale_x: Some(dw * dpi / (w_px * 25.4)),
                        scale_y: Some(dh * dpi / (h_px * 25.4)),
                        dpi: Some(dpi),
                    },
                );
            }
            y -= row_h + 4.0;
        }
        y -= 2.0;
    }

    // ── Procedurat (kur ka) ────────────────────────────────────────────────
    if !data.lines.is_empty() {
        turn(&mut layer, &mut y, 20.0);
        hline(&layer, ML, CR, y, 0.5, c_gray_mid());
        y -= 6.0;
        txt_l(&layer, &font_b, lx, y, "Procedurat", 10.0);
        y -= 6.0;
        for ln in &data.lines {
            let tooth = ln.tooth.as_deref().unwrap_or("").trim();
            let desc = if tooth.is_empty() { ln.title.clone() } else { format!("Dh.{tooth} - {}", ln.title) };
            let price = format!("{} x {} = {} EUR", money(ln.qty), money(ln.unit_price), money(ln.qty * ln.unit_price));
            for (i, t) in wrap_text(&desc, CW - 62.0, 9.0).iter().enumerate() {
                turn(&mut layer, &mut y, 5.0);
                txt_l(&layer, &font, lx, y, t, 9.0);
                if i == 0 {
                    txt_l(&layer, &font, CR - text_w(&price, 9.0), y, &price, 9.0);
                }
                y -= 5.0;
            }
        }
        let total = format!("Totali: {} EUR", money(data.total));
        turn(&mut layer, &mut y, 6.0);
        txt_l(&layer, &font_b, CR - text_w(&total, 10.0), y - 1.0, &total, 10.0);
        y -= 8.0;
    }

    // ── Nënshkrimi i mjekut ────────────────────────────────────────────────
    let name = opt(&data.doctor_name);
    // Pa mjek del vetëm vula e klinikës.
    if !name.is_empty() || data.marks_png.is_some() {
        let extra = if data.marks_png.is_some() { 26.0 } else { 0.0 };
        turn(&mut layer, &mut y, 26.0 + extra);
        let who = if name.is_empty() { String::new() } else { doctor_line(opt(&data.doctor_title), name) };
        let mut yy = (y - 10.0 - extra).min(50.0);
        if let Some(m) = &data.marks_png {
            place_png(&layer, m, CR - 70.0, yy + 5.5, 70.0, 26.0);
        }
        let code = match opt(&data.doctor_code) {
            "" => String::new(),
            c => format!("Kodi: {c}"),
        };
        hline(&layer, CR - 62.0, CR, yy + 5.0, 0.4, c_gray_mid());
        for (i, t) in [who.as_str(), opt(&data.doctor_specialty), code.as_str(), opt(&data.doctor_phone)].iter().enumerate() {
            if t.is_empty() {
                continue;
            }
            let t = clamp_text(t, 44);
            txt_l(&layer, if i == 0 { &font_b } else { &font }, CR - text_w(&t, 9.0), yy, &t, 9.0);
            yy -= 4.6;
        }
    }

    save_pdf(doc)
}

/// "Dr." vetëm një herë, edhe kur emri ose titulli e ka vetë.
fn doctor_line(title: &str, name: &str) -> String {
    let has_dr = name.to_lowercase().starts_with("dr") || name.to_lowercase().contains("dr.") || title.to_lowercase().contains("dr");
    let title = if title.is_empty() { String::new() } else { format!("{title} ") };
    format!("{title}{}{name}", if has_dr { "" } else { "Dr. " })
}

// ─── Offer PDF ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct OfferPdfData {
    pub clinic_name: String,
    pub clinic_address: Option<String>,
    pub clinic_phone: Option<String>,
    pub header_png: Option<Vec<u8>>,
    pub logo_png: Option<Vec<u8>>,
    pub offer_number: String,
    pub date: String,
    pub valid_until: Option<String>,
    pub client_name: String,
    pub client_phone: Option<String>,
    pub client_email: Option<String>,
    pub notes: Option<String>,
    pub lines: Vec<OfferPdfLine>,
    pub vat_pct: f64,
    pub subtotal: f64,
    pub vat_amount: f64,
    pub total: f64,
}

#[derive(Debug, Clone)]
pub struct OfferPdfLine {
    pub description: String,
    pub qty: f64,
    pub unit_price: f64,
    pub discount_pct: f64,
    pub line_total: f64,
}

// Offer table columns (mm from page left)
const O_NR_R: f32 = 23.0;
const O_DESC_L: f32 = 25.0;
const O_QTY_R: f32 = 115.0;
const O_PRICE_R: f32 = 140.0;
const O_DISC_R: f32 = 158.0;
const O_TOT_R: f32 = 196.0;

pub fn generate_offer_pdf(data: &OfferPdfData) -> anyhow::Result<Vec<u8>> {
    let (doc, page1, layer1) = PdfDocument::new("Oferte", Mm(PAGE_W), Mm(PAGE_H), "Layer 1");
    let font = doc
        .add_builtin_font(BuiltinFont::Helvetica)
        .context("font")?;
    let font_b = doc
        .add_builtin_font(BuiltinFont::HelveticaBold)
        .context("font bold")?;

    let mut page = page1;
    let mut layer = doc.get_page(page).get_layer(layer1);

    let date_str = fmt_date(&data.date);
    let valid_str = data
        .valid_until
        .as_deref()
        .map(fmt_date)
        .unwrap_or_else(|| "-".to_string());
    let nr_display = clamp_text(&data.offer_number, 20);

    let mut y = render_header(
        &layer,
        &font,
        &font_b,
        "OFERTE",
        &data.clinic_name,
        &format!("Nr. {}", nr_display),
        &format!("Data: {}", date_str),
        data.header_png.as_deref(),
        data.logo_png.as_deref(),
    );

    // ── Clinic address / phone row ─────────────────────────────────────────
    let addr = opt(&data.clinic_address);
    let phone = opt(&data.clinic_phone);
    if !addr.is_empty() || !phone.is_empty() {
        let combined = if !addr.is_empty() && !phone.is_empty() {
            format!("{}  |  Tel: {}", addr, phone)
        } else if !addr.is_empty() {
            addr.to_string()
        } else {
            format!("Tel: {}", phone)
        };
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            &clamp_text(&combined, 60),
            8.0,
            c_gray_text(),
        );
        y -= LH;
    }

    // ── Two-column: client + offer meta ───────────────────────────────────
    let mid = ML + CW * 0.52;

    ctxt_l(
        &layer,
        &font_b,
        ML,
        y,
        "Te dhenat e klientit",
        9.5,
        c_navy_text(),
    );
    ctxt_l(
        &layer,
        &font_b,
        mid,
        y,
        "Detajet e ofertes",
        9.5,
        c_navy_text(),
    );
    y -= LH;

    let mut left_y = y;
    let mut right_y = y;

    // Left: client info
    for (label, value) in &[
        ("Emri", data.client_name.as_str()),
        ("Tel", opt(&data.client_phone)),
        ("Email", opt(&data.client_email)),
    ] {
        if value.is_empty() {
            continue;
        }
        info_row(&layer, &font, ML, left_y, label, value, 17.0);
        left_y -= LH - 0.5;
    }

    // Right: offer meta
    for (label, value) in &[
        ("Nr. Ofertes", nr_display.as_str()),
        ("Data", date_str.as_str()),
        ("Vlefshmeria", valid_str.as_str()),
        ("Klinika", data.clinic_name.as_str()),
    ] {
        if value.is_empty() {
            continue;
        }
        info_row(&layer, &font, mid, right_y, label, value, 23.0);
        right_y -= LH - 0.5;
    }

    y = left_y.min(right_y) - 5.0;

    // Notes
    if !opt(&data.notes).is_empty() {
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            &format!("Shenime: {}", clamp_text(opt(&data.notes), 70)),
            8.5,
            c_gray_text(),
        );
        y -= LH;
    }

    // Navy divider
    hline(&layer, ML, CR, y, 1.2, c_navy());
    y -= 8.0;

    // ── Table header row ───────────────────────────────────────────────────
    let row_h = 7.5_f32;
    fill_rect(&layer, ML, y, CW, row_h, c_hdr_row());
    hline(&layer, ML, CR, y + row_h, 0.5, c_gray_mid());

    let th_y = y + 2.2;
    ctxt_r(&layer, &font_b, O_NR_R, th_y, "Nr", 8.5, c_navy_text());
    ctxt_l(
        &layer,
        &font_b,
        O_DESC_L,
        th_y,
        "Sherbimi",
        8.5,
        c_navy_text(),
    );
    ctxt_r(&layer, &font_b, O_QTY_R, th_y, "Sasia", 8.5, c_navy_text());
    ctxt_r(
        &layer,
        &font_b,
        O_PRICE_R,
        th_y,
        "Cmimi/njesi",
        8.5,
        c_navy_text(),
    );
    ctxt_r(&layer, &font_b, O_DISC_R, th_y, "Zb.%", 8.5, c_navy_text());
    ctxt_r(&layer, &font_b, O_TOT_R, th_y, "Totali", 8.5, c_navy_text());

    y -= 1.5;

    // ── Table rows ─────────────────────────────────────────────────────────
    if data.lines.is_empty() {
        check_y(&doc, &mut page, &mut layer, &mut y, LH + 4.0);
        y -= LH;
        ctxt_l(
            &layer,
            &font,
            O_DESC_L,
            y,
            "(pa sherbime)",
            9.0,
            c_gray_text(),
        );
        y -= 2.0;
    } else {
        for (idx, ln) in data.lines.iter().enumerate() {
            check_y(&doc, &mut page, &mut layer, &mut y, LH + 4.0);
            y -= LH;

            let desc = clamp_text(&ln.description, 45);

            if idx % 2 == 1 {
                fill_rect(&layer, ML, y - 1.5, CW, LH, c_row_alt());
            }

            txt_r(&layer, &font, O_NR_R, y, &(idx + 1).to_string(), 9.0);
            txt_l(&layer, &font, O_DESC_L, y, &desc, 9.0);
            txt_r(&layer, &font, O_QTY_R, y, &money(ln.qty), 9.0);
            txt_r(&layer, &font, O_PRICE_R, y, &money(ln.unit_price), 9.0);
            txt_r(
                &layer,
                &font,
                O_DISC_R,
                y,
                &format!("{}%", money(ln.discount_pct)),
                9.0,
            );
            txt_r(
                &layer,
                &font,
                O_TOT_R,
                y,
                &format!("{} EUR", money(ln.line_total)),
                9.0,
            );

            hline(&layer, ML, CR, y - 2.0, 0.2, c_gray_light());
        }
    }

    y -= 5.0;
    check_y(&doc, &mut page, &mut layer, &mut y, 50.0);

    // ── Totals section ─────────────────────────────────────────────────────
    hline(&layer, ML, CR, y, 1.2, c_navy());
    y -= LH + 1.0;

    // Subtotal line
    ctxt_l(&layer, &font, ML, y, "Nentotali:", 8.5, c_gray_text());
    ctxt_r(
        &layer,
        &font,
        CR,
        y,
        &format!("{} EUR", money(data.subtotal)),
        8.5,
        c_gray_text(),
    );
    y -= LH - 0.5;

    // VAT line (only if > 0)
    if data.vat_amount > 0.0 {
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            &format!("TVSH ({}%):", money(data.vat_pct)),
            8.5,
            c_gray_text(),
        );
        ctxt_r(
            &layer,
            &font,
            CR,
            y,
            &format!("{} EUR", money(data.vat_amount)),
            8.5,
            c_gray_text(),
        );
        y -= 3.0;
        hline(&layer, ML, CR, y, 0.4, c_gray_mid());
        y -= 3.0;
    }

    // Total highlight box
    let box_h = 11.0_f32;
    fill_rect(&layer, ML, y - box_h + 3.5, CW, box_h, c_navy());
    ctxt_l(
        &layer,
        &font_b,
        ML + 4.0,
        y - box_h + 7.0,
        "TOTALI",
        10.5,
        c_white(),
    );
    ctxt_r(
        &layer,
        &font_b,
        CR - 4.0,
        y - box_h + 6.5,
        &format!("{} EUR", money(data.total)),
        12.5,
        c_white(),
    );
    y -= box_h + 4.0;

    // Validity note footer
    if data.valid_until.is_some() {
        check_y(&doc, &mut page, &mut layer, &mut y, LH + 2.0);
        y -= LH;
        ctxt_l(
            &layer,
            &font,
            ML,
            y,
            &format!("* Kjo oferte vlen deri me {}", valid_str),
            8.0,
            c_gray_text(),
        );
    }

    // ── Footer ─────────────────────────────────────────────────────────────
    hline(&layer, ML, CR, 17.5, 0.4, c_gray_light());
    ctxt_c(
        &layer,
        &font,
        ML,
        CR,
        12.0,
        &format!(
            "Mjeku  |  {}  |  PROGRAMERI MJEKU  www.programeri.net",
            date_str
        ),
        7.5,
        c_gray_text(),
    );

    save_pdf(doc)
}

// ─── PDF serializer ───────────────────────────────────────────────────────────

fn save_pdf(doc: printpdf::PdfDocumentReference) -> anyhow::Result<Vec<u8>> {
    let mut writer = BufWriter::new(Cursor::new(Vec::<u8>::new()));
    doc.save(&mut writer)
        .map_err(|e| anyhow!("save pdf: {e}"))?;
    let cursor = writer.into_inner().map_err(|e| anyhow!("flush: {e}"))?;
    let mut bytes = cursor.into_inner();
    drop_null_masks(&mut bytes);
    Ok(bytes)
}

/// printpdf shkruan "/SMask null" te çdo figurë pa maskë; Windows.Data.Pdf (printimi) atëherë nuk e vizaton
/// figurën fare (logo, vulë, nënshkrim). Zëvendësohet me hapësira: gjatësia dhe pozitat e PDF-së s'ndryshojnë.
fn drop_null_masks(bytes: &mut [u8]) {
    const KEY: &[u8] = b"/SMask null/BBox";
    const MASK: usize = b"/SMask null".len();
    let mut i = 0;
    while i + KEY.len() <= bytes.len() {
        if &bytes[i..i + KEY.len()] == KEY {
            bytes[i..i + MASK].fill(b' ');
            i += KEY.len();
        } else {
            i += 1;
        }
    }
}

// ─── Sample generation (tests only) ──────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_sample_invoice_pdf() {
        let data = InvoicePdfData {
            clinic_name: "Klinika Dentare Smile".to_string(),
            header_png: None,
            logo_png: None,
            invoice_id: "F-2026-0042".to_string(),
            date: Some("2026-06-27".to_string()),
            client_name: "Gentiana Berisha".to_string(),
            client_code: Some("KB-00142".to_string()),
            client_dob: Some("1985-03-14".to_string()),
            client_address: Some("Rr. Nene Tereza, Nr. 24".to_string()),
            client_city: Some("Prishtine".to_string()),
            client_phone: Some("+383 44 123 456".to_string()),
            client_email: Some("gberisha@email.com".to_string()),
            notes: None,
            bank_account: Some("NL91 ABNA 0417 1643 00".to_string()),
            lines: vec![
                InvoiceLine {
                    tooth: Some("11".to_string()),
                    title: "Ekzaminim dhe konsulte dentare".to_string(),
                    qty: 1.0,
                    unit_price: 20.0,
                    fiscal: true,
                    vat_code: "C".to_string(),
                },
                InvoiceLine {
                    tooth: Some("21".to_string()),
                    title: "Mbushje kompozite klase II".to_string(),
                    qty: 1.0,
                    unit_price: 75.0,
                    fiscal: true,
                    vat_code: "C".to_string(),
                },
                InvoiceLine {
                    tooth: Some("22".to_string()),
                    title: "Mbushje kompozite klase II".to_string(),
                    qty: 1.0,
                    unit_price: 75.0,
                    fiscal: true,
                    vat_code: "C".to_string(),
                },
                InvoiceLine {
                    tooth: None,
                    title: "Radiografi periapikale".to_string(),
                    qty: 2.0,
                    unit_price: 15.0,
                    fiscal: true,
                    vat_code: "E".to_string(),
                },
                InvoiceLine {
                    tooth: None,
                    title: "Pastrim profesional (profilaksi)".to_string(),
                    qty: 1.0,
                    unit_price: 40.0,
                    fiscal: false,
                    vat_code: "A".to_string(),
                },
            ],
            total: 225.0,
            fiscal_total: 185.0,
            non_fiscal_total: 40.0,
        };
        let pdf = render_invoice_pdf(&data).expect("render invoice");
        // Keep the test independent from the developer's Windows account and filesystem.
        // Rendering must produce a complete PDF document in memory.
        assert!(pdf.starts_with(b"%PDF-"), "invoice is not a PDF document");
        assert!(
            pdf.windows(5).any(|part| part == b"%%EOF"),
            "invoice PDF is incomplete"
        );
        assert!(pdf.len() > 1000, "invoice PDF is unexpectedly small");
    }

    #[test]
    fn generate_sample_visit_pdf() {
        let data = VisitPdfData {
            page_format: "a4".to_string(),
            clinic_name: "Klinika Dentare Smile".to_string(),
            header_png: None,
            logo_png: None,
            visit_id: "V-2026-0198".to_string(),
            protocol_no: Some("0120/2026".to_string()),
            client_allergies: Some("Penicilinë".to_string()),
            client_personal_no: Some("1000000000".to_string()),
            client_gender: Some("F".to_string()),
            doctor_title: None,
            doctor_specialty: Some("Stomatolog".to_string()),
            doctor_phone: Some("+383 44 000 000".to_string()),
            doctor_code: Some("DR01".to_string()),
            marks_png: std::env::var("MJEKU_PDF_MARKS").ok().and_then(|p| std::fs::read(p).ok()),
            ekg: Some("Ritem sinusal".to_string()),
            eho: None,
            eho_photos: Vec::new(),
            others: None,
            contact: ClinicContact { phone: "+383 44 111 111".into(), address: "Rr. Test 1, Prizren".into(), business_no: "810000000".into(), email: "test@example.com".into() },
            date: Some("2026-06-27".to_string()),
            visit_time: Some("10:30".to_string()),
            status: "Final".to_string(),
            doctor_name: Some("Artan Krasniqi".to_string()),
            client_name: "Gentiana Berisha".to_string(),
            client_code: Some("KB-00142".to_string()),
            client_dob: Some("1985-03-14".to_string()),
            client_address: Some("Rr. Nene Tereza, Nr. 24".to_string()),
            client_city: Some("Prishtine".to_string()),
            client_phone: Some("+383 44 123 456".to_string()),
            client_email: Some("gberisha@email.com".to_string()),
            notes: None,
            body_weight: Some("68".to_string()),
            body_weight_unit: Some("kg".to_string()),
            body_height: Some("167".to_string()),
            body_height_unit: Some("cm".to_string()),
            head_circumference: None, head_circumference_unit: None,
            body_temperature: Some("36.7".to_string()),
            body_temperature_unit: Some("C".to_string()),
            blood_oxygen: Some("98".to_string()),
            blood_oxygen_unit: Some("%".to_string()),
            glycemia: None, glycemia_unit: None,
            pulse: Some("72".to_string()),
            pulse_unit: Some("bpm".to_string()),
            bmi: Some("24.4".to_string()),
            blood_pressure_systolic: Some("120".to_string()),
            blood_pressure_diastolic: Some("80".to_string()),
            blood_pressure_unit: Some("mmHg".to_string()),
            complaints: Some("Pacientja ankohet per dhembje te lehte ne dhembin 21 gjate kafshimit. Dhembja ka filluar para 5 ditesh.".to_string()),
            additional_notes: Some("Historia dentare: mbushje te medha ne sektoren posteriore. Pacientja nuk ka alergji te njohura ndaj anestetikeve.".to_string()),
            controls: Some("Kontroll i rekomandueshme pas 2 javesh.".to_string()),
            remarks: None,
            analyses: None,
            advice: Some("Evitoni ushqimet e ftohta dhe te ngrohta per 48 ore. Perdorni paste me fluoride.".to_string()),
            therapies: Some("Aplikuar anestezi lokale. Heqja e mbushjes se vjeter dhe ri-mbushja me kompozit.".to_string()),
            diagnosis: Some("Karies sekondar dhembit 21, klase II sipas Black.".to_string()),
            examinations: Some("Ekzaminim klinik dhe radiografik. Testi i vitalitetit pozitiv.".to_string()),
            lines: vec![
                InvoiceLine {
                    tooth: Some("21".to_string()),
                    title: "Mbushje kompozite klase II".to_string(),
                    qty: 1.0, unit_price: 75.0, fiscal: true, vat_code: "C".to_string(),
                },
                InvoiceLine {
                    tooth: None,
                    title: "Radiografi periapikale".to_string(),
                    qty: 1.0, unit_price: 15.0, fiscal: true, vat_code: "E".to_string(),
                },
            ],
            total: 90.0,
        };
        let pdf = render_visit_pdf(&data).expect("render visit");
        let mut long = data.clone();
        long.page_format = "a5".into();
        long.client_allergies = Some("Penicilinë, ibuprofen, aspirinë, fara, pluhur, polen, mjaltë, vezë, qumësht, peshk, arra dhe kikirikë; reagim i rëndë".into());
        long.ekg = Some("Ritëm sinusal i rregullt, pa ndryshime të segmentit ST. ".repeat(8));
        long.complaints = Some("Dhimbje e shpinës pas lëndimit që 3-4 ditë, përkeqësohet gjatë lëvizjes. ".repeat(30));
        long.examinations = Some("Në prekje reagon pak në dhimbje. ".repeat(60));
        long.logo_png = None;
        let long_pdf = render_visit_pdf(&long).expect("render long visit");
        // 0.6.32: fotot e EHO-s (JPEG dhe PNG) shtohen në raport dhe e zmadhojnë PDF-in.
        let mut with_photos = data.clone();
        let mut jpg = Cursor::new(Vec::new());
        printpdf::image_crate::DynamicImage::new_rgb8(1600, 1200)
            .write_to(&mut jpg, printpdf::image_crate::ImageOutputFormat::Jpeg(85))
            .unwrap();
        let mut png = Cursor::new(Vec::new());
        printpdf::image_crate::DynamicImage::new_rgb8(300, 400)
            .write_to(&mut png, printpdf::image_crate::ImageOutputFormat::Png)
            .unwrap();
        with_photos.eho = Some("Mëlçi e zmadhuar (16,8 cm).".into());
        with_photos.eho_photos = vec![jpg.into_inner(), png.into_inner(), b"jo foto".to_vec()];
        let photo_pdf = render_visit_pdf(&with_photos).expect("render visit with EHO photos");
        assert!(photo_pdf.len() > pdf.len(), "fotot e EHO-s duhet të shtohen në PDF");
        if let Ok(dir) = std::env::var("MJEKU_PDF_DIR") {
            std::fs::write(format!("{dir}/raport-eho-foto.pdf"), &photo_pdf).unwrap();
        }
        let rc = PrescriptionPdfData {
            clinic_name: "Klinika Test".into(), logo_png: None, format: "a5".into(), kind: "recete".into(), doc_title: None,
            number: Some("RC-2026-1-0001".into()), date: "2026-12-03".into(), doctor_name: Some("Artan Krasniqi".into()), doctor_title: None,
            doctor_specialty: Some("Spec. i mjekësisë familjare".into()), doctor_phone: Some("+383 44 000 000".into()),
            doctor_code: Some("DR01".into()), marks_png: data.marks_png.clone(),
            client_name: Some("Pacient Test".into()), client_dob: Some("1968-01-01".into()), client_code: Some("002091".into()),
            client_address: Some("Rr. Test, Prizren".into()), client_gender: Some("M".into()), client_phone: Some("044".into()), client_personal_no: Some("1000000000".into()),
            client_allergies: long.client_allergies.clone(), vitals: Some("Tensioni arterial: 160/80 mmHg; Pulsi: 72 bpm; EKG: ritëm sinusal".into()),
            protocol_no: Some("1204/26".into()), contact: data.contact.clone(),
            diagnosis: Some("St post Laesio traumatica reg infrascapular lat sin".into()),
            content: Some((1..=24).map(|i| format!("Barna nr {i} tbl. 600mg 2x1 pas buke 30 min, e shoqëruar me shumë ujë dhe pa alkool")).collect::<Vec<_>>().join("\n")),
        };
        for f in ["a4", "a5", "80", "58"] {
            let mut x = rc.clone();
            x.format = f.into();
            let out = render_prescription_pdf(&x).expect("render prescription");
            if let Ok(dir) = std::env::var("MJEKU_PDF_DIR") {
                std::fs::write(format!("{dir}/receta-{f}.pdf"), &out).unwrap();
            }
        }
        if let Ok(dir) = std::env::var("MJEKU_PDF_DIR") {
            std::fs::write(format!("{dir}/raport.pdf"), &pdf).unwrap();
            let mut demo = data.clone();
            demo.clinic_name = std::env::var("MJEKU_PDF_CLINIC").unwrap_or_else(|_| "Poliklinika Shembull".into());
            demo.logo_png = std::env::var("MJEKU_PDF_LOGO").ok().and_then(|p| std::fs::read(p).ok());
            demo.lines.clear();
            demo.client_name = "Arta Shembull".into();
            demo.ekg = Some("Ritëm sinusal".into());
            demo.others = Some("Pa veçori".into());
            demo.blood_pressure_systolic = Some("160".into());
            demo.protocol_no = Some("1204/26".into());
            demo.doctor_name = Some("Agim Shembull".into());
            demo.doctor_specialty = Some("Spec. i mjekësisë familjare".into());
            demo.complaints = Some("Dhimbje e shpinës pas lëndimit, që 3-4 ditë.".into());
            demo.examinations = Some("Në prekje reagon pak në dhimbje.".into());
            demo.diagnosis = Some("St. post laesio traumatica reg. infrascapularis".into());
            demo.therapies = Some("1. tbl. Paracetamol 500 mg 3x1
2. ung. Diclofenac 2x në ditë".into());
            demo.advice = Some("Nëse për 2-3 ditë nuk kalon, të lajmërohet.".into());
            demo.additional_notes = None;
            std::fs::write(format!("{dir}/shembull-raport.pdf"), render_visit_pdf(&demo).unwrap()).unwrap();
            for f in ["a5", "80"] {
                let mut x = rc.clone();
                x.format = f.into();
                x.clinic_name = demo.clinic_name.clone();
                x.logo_png = demo.logo_png.clone();
                x.client_name = Some(demo.client_name.clone());
                x.client_dob = demo.client_dob.clone();
                x.client_gender = Some("F".into());
                x.client_address = Some("Rr. Nene Tereza, Nr. 24, Prishtine".into());
                x.client_phone = demo.client_phone.clone();
                x.client_code = demo.client_code.clone();
                x.client_allergies = demo.client_allergies.clone();
                x.doctor_name = demo.doctor_name.clone();
                x.diagnosis = demo.diagnosis.clone();
                x.content = Some("tbl. Paracetamol 500 mg 3x1
ung. Diclofenac 2x në ditë".into());
                std::fs::write(format!("{dir}/shembull-receta-{f}.pdf"), render_prescription_pdf(&x).unwrap()).unwrap();
            }
            std::fs::write(format!("{dir}/raport-a5.pdf"), &long_pdf).unwrap();
        }
        let mut with_marks = rc.clone();
        let mut marks = Vec::new();
        printpdf::image_crate::DynamicImage::new_rgb8(20, 10)
            .write_to(&mut std::io::Cursor::new(&mut marks), printpdf::image_crate::ImageOutputFormat::Png)
            .unwrap();
        with_marks.marks_png = Some(marks);
        let out = render_prescription_pdf(&with_marks).unwrap();
        assert!(out.windows(6).any(|w| w == b"/Image"), "figura mungon");
        assert!(!out.windows(11).any(|w| w == b"/SMask null"), "Windows nuk e printon figurën");
        // Portable across Windows accounts, macOS and CI: no hardcoded output path.
        assert!(pdf.starts_with(b"%PDF-"), "visit is not a PDF document");
        assert!(
            pdf.windows(5).any(|part| part == b"%%EOF"),
            "visit PDF is incomplete"
        );
        assert!(pdf.len() > 1000, "visit PDF is unexpectedly small");
    }
}

// ─── Receta mjekesore ────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct PrescriptionPdfData {
    pub clinic_name: String,
    pub logo_png: Option<Vec<u8>>,
    pub format: String,            // a4 | a5 | termik
    pub kind: String,              // recete | udhezim
    pub doc_title: Option<String>, // titulli i udhezimit, p.sh. "Udhezim per Prizren"
    pub number: Option<String>,    // numri "RC-2026-1-0042" (UD per udhezim); bosh ne parapamje
    pub date: String,              // YYYY-MM-DD
    pub doctor_name: Option<String>,
    pub doctor_title: Option<String>,
    pub doctor_specialty: Option<String>,
    pub client_name: Option<String>,
    pub client_dob: Option<String>,
    pub client_code: Option<String>,
    pub client_address: Option<String>,
    pub client_gender: Option<String>,
    pub client_phone: Option<String>,
    pub client_personal_no: Option<String>,
    pub client_allergies: Option<String>,
    pub vitals: Option<String>, // "Tensioni arterial: 160/80 mmHg; EKG: ..."
    pub protocol_no: Option<String>,
    pub doctor_phone: Option<String>,
    pub doctor_code: Option<String>,
    /// Vula + nënshkrimi (një foto), ose asgjë.
    pub marks_png: Option<Vec<u8>>,
    pub contact: ClinicContact,
    pub diagnosis: Option<String>,
    pub content: Option<String>, // rreshtat e recetes / teksti i udhezimit; bosh => vija
}

fn center_x(page_w: f32, text: &str, sz: f32) -> f32 {
    // Perafrim i gjeresise per Helvetica (~0.5 em per karakter).
    let w = text.chars().count() as f32 * sz * 0.176;
    ((page_w - w) / 2.0).max(2.0)
}

pub fn render_prescription_pdf(data: &PrescriptionPdfData) -> anyhow::Result<Vec<u8>> {
    let (pw, ph, ml): (f32, f32, f32) = match data.format.as_str() {
        "a5" => (148.0, 210.0, 10.0),
        // Termik: 80mm ("termik" i vjetër ose "80") dhe 58mm ("58").
        "termik" | "80" => (80.0, 210.0, 4.0),
        "58" => (58.0, 210.0, 3.0),
        _ => (210.0, 297.0, 16.0),
    };
    let cr = pw - ml;
    let cw = cr - ml;
    let is_thermal = matches!(data.format.as_str(), "termik" | "80" | "58");
    let lh: f32 = if is_thermal { 4.6 } else { 6.0 };
    let base_sz: f32 = if is_thermal { 7.5 } else { 9.5 };

    let (doc, page1, layer1) = PdfDocument::new("Recete", Mm(pw), Mm(ph), "Layer 1");
    let font = doc
        .add_builtin_font(BuiltinFont::Helvetica)
        .context("font")?;
    let font_b = doc
        .add_builtin_font(BuiltinFont::HelveticaBold)
        .context("font bold")?;
    let mut layer = doc.get_page(page1).get_layer(layer1);

    let mut y = ph - (if is_thermal { 6.0 } else { 12.0 });

    // ── Koka: si te raporti (A4/A5); në letër të ngushtë logoja në mes ─────
    let logo = data.logo_png.as_deref().map(flatten_png);
    let (c1, c2) = if is_thermal { ([0.0; 3], [0.0; 3]) } else { brand_colors(logo.as_deref()) };
    let name_sz = if is_thermal { 10.0 } else { 14.0 };
    if is_thermal {
        if let Some(lb) = &logo {
            place_png(&layer, lb, ml, y - 14.0, cw, 14.0);
            y -= 18.0;
        }
        let x = ((pw - text_w(&data.clinic_name, name_sz) * 0.95) / 2.0).max(ml);
        txt_l(&layer, &font_b, x, y, &data.clinic_name, name_sz);
        y -= lh;
    } else {
        let logo_w = if logo.is_some() { cw * 0.36 } else { 0.0 };
        if let Some(lb) = &logo {
            place_png(&layer, lb, ml, y - 22.0, logo_w, 22.0);
        }
        let tx = ml + if logo.is_some() { logo_w + 6.0 } else { 0.0 };
        let mut ty = y - 6.0;
        for line in wrap_text(&data.clinic_name, cr - tx, name_sz).iter().take(2) {
            ctxt_l(&layer, &font_b, tx, ty, line, name_sz, rgb(c1));
            ty -= 6.0;
        }
        for line in [&data.contact.address, &data.contact.phone] {
            if !line.is_empty() {
                ctxt_l(&layer, &font, tx, ty, &clamp_text(line, 48), 8.5, c_gray_text());
                ty -= 4.5;
            }
        }
        y = if logo.is_some() { (y - 24.0).min(ty) } else { ty };
    }
    fill_rect(&layer, ml, y, cw * 0.7, 1.2, rgb(c1));
    fill_rect(&layer, ml + cw * 0.7, y, cw * 0.3, 1.2, rgb(c2));
    y -= lh + 2.5;

    // Titulli i dokumentit.
    let title_text = if data.kind == "udhezim" {
        data.doc_title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "UDHEZIM".to_string())
            .to_uppercase()
    } else {
        "RECETE MJEKESORE".to_string()
    };
    let t_sz = if is_thermal { 9.0 } else { 12.5 };
    ctxt_l(
        &layer,
        &font_b,
        ((pw - text_w(&title_text, t_sz) * 0.95) / 2.0).max(ml),
        y,
        &title_text,
        t_sz,
        rgb(c1),
    );
    y -= lh;
    let date_line = match data.number.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        Some(nr) => format!("Nr. {}   ·   Data: {}", nr, fmt_date(&data.date)),
        None => format!("Data: {}", fmt_date(&data.date)),
    };
    ctxt_l(
        &layer,
        &font,
        center_x(pw, &date_line, base_sz - 1.0),
        y,
        &date_line,
        base_sz - 1.0,
        c_label(),
    );
    y -= lh + 2.0;

    // ── Pacienti ───────────────────────────────────────────────────────────
    let name = opt(&data.client_name).trim().to_string();
    let dob = fmt_date(opt(&data.client_dob));
    ctxt_l(&layer, &font, ml, y, "Pacienti:", base_sz - 1.0, c_label());
    let px = ml + (if is_thermal { 13.0 } else { 18.0 });
    if name.is_empty() {
        hline(&layer, px, cr, y - 1.0, 0.4, c_label());
    } else {
        txt_l(
            &layer,
            &font_b,
            px,
            y,
            &clamp_text(&name, if is_thermal { 24 } else { 40 }),
            base_sz + 0.5,
        );
    }
    y -= lh + 1.0;
    ctxt_l(
        &layer,
        &font,
        ml,
        y,
        "Datelindja:",
        base_sz - 1.0,
        c_label(),
    );
    let dx = ml + (if is_thermal { 15.0 } else { 20.0 });
    if dob.trim().is_empty() || dob.trim() == "-" {
        hline(&layer, dx, ml + cw * 0.6, y - 1.0, 0.4, c_label());
    } else {
        txt_l(&layer, &font, dx, y, &dob, base_sz);
    }
    if let Some(code) = data
        .client_code
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
    {
        if !is_thermal {
            ctxt_l(
                &layer,
                &font,
                ml + cw * 0.65,
                y,
                &format!("Kodi: {}", code),
                base_sz - 1.0,
                c_label(),
            );
        }
    }
    y -= lh + 1.0;

    // Rreshtat tjerë të pacientit; alergjia gjithmonë e plotë (nuk pritet).
    // Me vulë: vula mbi vijë, emri poshtë saj, që barnat të mos shtyhen në faqe të dytë.
    let marks = data.marks_png.is_some();
    let bottom: f32 = match (is_thermal, marks) {
        (true, false) => 34.0,
        (true, true) => 47.0,
        (false, false) => 52.0,
        (false, true) => 58.0,
    };
    let mut info: Vec<(&str, &str, bool)> = Vec::new();
    if !is_thermal {
        info.push(("Numri personal", opt(&data.client_personal_no), false));
        info.push(("Adresa", opt(&data.client_address), false));
        info.push(("Gjinia", opt(&data.client_gender), false));
        info.push(("Telefoni", opt(&data.client_phone), false));
    }
    info.push(("Nr. i protokollit", opt(&data.protocol_no), false));
    info.push(("Alergjia", opt(&data.client_allergies), true));
    if !is_thermal {
        info.push(("Parametrat", opt(&data.vitals), false));
    }
    if data.kind != "udhezim" {
        info.push(("Diagnoza", opt(&data.diagnosis), false));
    }
    for (label, value, bold) in info.into_iter().filter(|(l, v, _)| !v.is_empty() || *l == "Diagnoza") {
        let label = format!("{label}:");
        let lw = text_w(&label, base_sz) + 2.0;
        ctxt_l(&layer, &font, ml, y, &label, base_sz - 1.0, c_label());
        if value.is_empty() {
            hline(&layer, ml + lw, cr, y - 1.0, 0.4, c_label());
            y -= lh;
            continue;
        }
        for t in wrap_text(value, cw - lw, base_sz) {
            if bold && !is_thermal {
                ctxt_l(&layer, &font_b, ml + lw, y, &t, base_sz, rgb([0.70, 0.05, 0.05]));
            } else {
                txt_l(&layer, if bold { &font_b } else { &font }, ml + lw, y, &t, base_sz);
            }
            y -= lh - 0.8;
        }
        y -= 0.8;
    }
    y -= if is_thermal { 3.0 } else { 5.0 };

    // ── Permbajtja ─────────────────────────────────────────────────────────
    if data.kind != "udhezim" {
        ctxt_l(
            &layer,
            &font_b,
            ml,
            y,
            "Rp./",
            if is_thermal { 11.0 } else { 15.0 },
            rgb(c1),
        );
        y -= lh + 2.5;
    }

    let content = opt(&data.content).trim().to_string();
    let row_h = lh + (if is_thermal { 2.5 } else { 4.0 });
    if content.is_empty() {
        // Dokument i zbrazet: vija per plotesim me kimik.
        let n = if is_thermal { 10 } else { 9 };
        for i in 0..n {
            if i % 2 == 0 && !is_thermal {
                fill_rect(&layer, ml, y - row_h + 2.0, cw, row_h, if is_thermal { c_white() } else { tint(c1, 0.07) });
            }
            hline(&layer, ml + 2.0, cr - 2.0, y - row_h + 3.0, 0.4, c_label());
            y -= row_h;
        }
    } else {
        // Çdo rresht thyhet dhe vazhdon në faqe të re: asnjë bar nuk lihet jashtë.
        let recipe = data.kind != "udhezim";
        let sz = base_sz + 0.5;
        let tx = ml + (if !recipe { 2.0 } else if is_thermal { 7.0 } else { 10.0 });
        let step = lh - 0.6;
        for (i, t) in content.lines().map(str::trim).filter(|t| !t.is_empty()).enumerate() {
            let lines = wrap_text(t, cr - 2.0 - tx, sz);
            // Bari dhe doza rrinë bashkë në një faqe (përveç tekstit më të gjatë se vetë faqja).
            let whole = (lines.len() as f32 * step).min(ph - bottom - 24.0);
            for (j, t) in lines.iter().enumerate() {
                let need = if j == 0 { whole } else { step };
                if y - need - 2.0 < bottom {
                    let (p, l) = doc.add_page(Mm(pw), Mm(ph), "Layer");
                    layer = doc.get_page(p).get_layer(l);
                    let cont = format!("{}  (vazhdim)", opt(&data.client_name));
                    txt_l(&layer, &font_b, ml, ph - 9.0, &cont, base_sz);
                    y = ph - 16.0;
                }
                if i % 2 == 0 {
                    fill_rect(&layer, ml, y - step - 1.6, cw, step + 0.1, if is_thermal { c_white() } else { tint(c1, 0.07) });
                }
                if recipe && j == 0 {
                    ctxt_l(&layer, &font_b, ml + 1.5, y - step, &format!("{}.", i + 1), base_sz - 1.0, rgb(c1));
                }
                txt_l(&layer, &font, tx, y - step, t, sz);
                y -= step;
            }
            y -= 1.8;
        }
    }

    // ── Fundi: mjeku + nenshkrimi + specializimi ───────────────────────────
    let sig_y: f32 = if is_thermal { 22.0 } else { 34.0 };
    let doc_name = opt(&data.doctor_name).trim().to_string();
    let name_line = if doc_name.is_empty() {
        "Mjeku".to_string()
    } else {
        doctor_line(opt(&data.doctor_title), &doc_name)
    };
    let spec = data
        .doctor_specialty
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .unwrap_or("");

    let sx = if is_thermal { ml } else { cr - 70.0 };
    let sw = if is_thermal { cw } else { 70.0 };
    if let Some(m) = &data.marks_png {
        place_png(&layer, m, sx, sig_y + 0.6, sw, 22.0);
    }
    ctxt_l(
        &layer,
        &font_b,
        sx,
        if marks { sig_y - 4.2 } else { sig_y + lh + 1.0 },
        &name_line,
        base_sz,
        rgb(c1),
    );
    hline(&layer, sx, sx + sw, sig_y, 0.5, c_label());
    ctxt_l(
        &layer,
        &font,
        sx,
        if marks { sig_y - 8.6 } else { sig_y - lh + 1.5 },
        &match [spec, opt(&data.doctor_phone)].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(", ") {
            s if s.is_empty() => "Nenshkrimi".to_string(),
            s => s,
        },
        base_sz - 1.0,
        c_label(),
    );

    if !opt(&data.doctor_code).is_empty() {
        let t = format!("Kodi: {}", opt(&data.doctor_code));
        ctxt_l(&layer, &font, sx, if marks { sig_y - 13.0 } else { sig_y - 2.0 * lh + 2.2 }, &t, base_sz - 1.0, c_label());
    }

    if !is_thermal {
        ctxt_l(
            &layer,
            &font,
            ml,
            12.0,
            &[data.contact.phone.as_str(), data.contact.address.as_str(), data.contact.business_no.as_str(), data.contact.email.as_str()]
                .iter()
                .map(|x| x.trim())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("  |  "),
            7.0,
            c_label(),
        );
    }

    save_pdf(doc)
}
