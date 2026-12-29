use crate::config::AppConfig;
use crate::db::fetch_monthly_report;
use crate::models::{EmployeeReport, MonthlyReportData};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use anyhow::{bail, Context, Result};
use chrono::{Datelike, NaiveDate};
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use imageproc::drawing::{
    draw_filled_circle_mut, draw_filled_rect_mut, draw_hollow_rect_mut, draw_line_segment_mut,
    draw_text_mut,
};
use imageproc::rect::Rect;
use printpdf::path::{PaintMode, WindingOrder};
use printpdf::{
    BuiltinFont, Color, IndirectFontRef, Line, Mm, PdfDocument, PdfDocumentReference, PdfLayerReference,
    Point, Polygon, Rgb as PdfRgb,
};
use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};

// A4 Portrait in points (210mm x 297mm)
const PAGE_W_PT: f32 = 595.2756;
const PAGE_H_PT: f32 = 841.8898;

// Palette matching AttendanceRegister.pyw
const NAVY: (u8, u8, u8) = (0x17, 0x36, 0x5D);
const BLUE: (u8, u8, u8) = (0x25, 0x63, 0xEB);
const STRIPE: (u8, u8, u8) = (0xF7, 0xF9, 0xFC);
const BORDER: (u8, u8, u8) = (0xD8, 0xE1, 0xED);
const TEXT: (u8, u8, u8) = (0x18, 0x25, 0x38);
const MUTED: (u8, u8, u8) = (0x64, 0x74, 0x8B);
const AMBER_FILL: (u8, u8, u8) = (0xFF, 0xF8, 0xE8);
const WHITE: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);

#[inline]
fn pt(val: f32) -> Mm {
    Mm(val * 25.4 / 72.0)
}

#[inline]
fn pdf_rgb(c: (u8, u8, u8)) -> Color {
    Color::Rgb(PdfRgb::new(
        c.0 as f32 / 255.0,
        c.1 as f32 / 255.0,
        c.2 as f32 / 255.0,
        None,
    ))
}

#[inline]
fn img_rgb(c: (u8, u8, u8)) -> Rgb<u8> {
    Rgb([c.0, c.1, c.2])
}

struct FontBytes {
    regular: Option<Vec<u8>>,
    bold: Option<Vec<u8>>,
}

fn load_windows_arial_bytes() -> FontBytes {
    let win_dir = std::env::var_os("WINDIR")
        .or_else(|| std::env::var_os("SystemRoot"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let win_fonts = win_dir.join("Fonts");
    for (reg_name, bold_name) in [
        ("arial.ttf", "arialbd.ttf"),
        ("segoeui.ttf", "segoeuib.ttf"),
        ("calibri.ttf", "calibrib.ttf"),
        ("tahoma.ttf", "tahomabd.ttf"),
    ] {
        let reg_path = win_fonts.join(reg_name);
        let bold_path = win_fonts.join(bold_name);
        if reg_path.exists() && bold_path.exists() {
            if let (Ok(r), Ok(b)) = (fs::read(&reg_path), fs::read(&bold_path)) {
                return FontBytes {
                    regular: Some(r),
                    bold: Some(b),
                };
            }
        }
    }
    FontBytes {
        regular: None,
        bold: None,
    }
}

struct PdfFontPair {
    reg_pdf: IndirectFontRef,
    bold_pdf: IndirectFontRef,
}

fn register_pdf_fonts(doc: &PdfDocumentReference, bytes: &FontBytes) -> Result<PdfFontPair> {
    if let (Some(reg_b), Some(bold_b)) = (&bytes.regular, &bytes.bold) {
        if let (Ok(reg_pdf), Ok(bold_pdf)) = (
            doc.add_external_font(Cursor::new(reg_b.as_slice())),
            doc.add_external_font(Cursor::new(bold_b.as_slice())),
        ) {
            return Ok(PdfFontPair { reg_pdf, bold_pdf });
        }
    }
    let reg_pdf = doc
        .add_builtin_font(BuiltinFont::Helvetica)
        .context("add Helvetica font")?;
    let bold_pdf = doc
        .add_builtin_font(BuiltinFont::HelveticaBold)
        .context("add Helvetica-Bold font")?;
    Ok(PdfFontPair { reg_pdf, bold_pdf })
}

fn measure_text_pt(font: Option<&FontRef<'_>>, text: &str, font_size: f32) -> f32 {
    if let Some(f) = font {
        let scaled = f.as_scaled(PxScale::from(font_size));
        let mut width = 0.0f32;
        let mut prev_glyph = None;
        for ch in text.chars() {
            let gid = f.glyph_id(ch);
            if let Some(prev) = prev_glyph {
                width += scaled.kern(prev, gid);
            }
            width += scaled.h_advance(gid);
            prev_glyph = Some(gid);
        }
        width
    } else {
        text.chars().count() as f32 * font_size * 0.52
    }
}

fn truncate_text_pt(font: Option<&FontRef<'_>>, text: &str, font_size: f32, max_width: f32) -> String {
    if measure_text_pt(font, text, font_size) <= max_width {
        return text.to_string();
    }
    let mut s: Vec<char> = text.chars().collect();
    while !s.is_empty() {
        let candidate: String = s.iter().collect::<String>() + "...";
        if measure_text_pt(font, &candidate, font_size) <= max_width {
            let trimmed = s.iter().collect::<String>().trim_end().to_string();
            return if trimmed.is_empty() {
                "...".to_string()
            } else {
                format!("{trimmed}...")
            };
        }
        s.pop();
    }
    "...".to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn pdf_draw_rect(
    layer: &PdfLayerReference,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fill: Option<(u8, u8, u8)>,
    stroke: Option<((u8, u8, u8), f32)>,
) {
    let pts = vec![
        (Point::new(pt(x), pt(y)), false),
        (Point::new(pt(x + w), pt(y)), false),
        (Point::new(pt(x + w), pt(y + h)), false),
        (Point::new(pt(x), pt(y + h)), false),
    ];
    if let Some(c) = fill {
        layer.set_fill_color(pdf_rgb(c));
        layer.add_polygon(Polygon {
            rings: vec![pts.clone()],
            mode: PaintMode::Fill,
            winding_order: WindingOrder::NonZero,
        });
    }
    if let Some((c, lw)) = stroke {
        layer.set_outline_color(pdf_rgb(c));
        layer.set_outline_thickness(lw);
        layer.add_polygon(Polygon {
            rings: vec![pts],
            mode: PaintMode::Stroke,
            winding_order: WindingOrder::NonZero,
        });
    }
}

fn pdf_draw_round_rect(
    layer: &PdfLayerReference,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    fill: (u8, u8, u8),
) {
    let r = r.min(w * 0.5).min(h * 0.5);
    let steps = 5;
    let mut ring = Vec::with_capacity(steps * 4 + 4);
    let corners = [
        (x + w - r, y + r, -std::f32::consts::FRAC_PI_2, 0.0),
        (x + w - r, y + h - r, 0.0, std::f32::consts::FRAC_PI_2),
        (x + r, y + h - r, std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
        (x + r, y + r, std::f32::consts::PI, 3.0 * std::f32::consts::FRAC_PI_2),
    ];
    for &(cx, cy, a0, a1) in &corners {
        for i in 0..=steps {
            let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
            ring.push((Point::new(pt(cx + r * a.cos()), pt(cy + r * a.sin())), false));
        }
    }
    layer.set_fill_color(pdf_rgb(fill));
    layer.add_polygon(Polygon {
        rings: vec![ring],
        mode: PaintMode::Fill,
        winding_order: WindingOrder::NonZero,
    });
}

fn pdf_draw_line(layer: &PdfLayerReference, x1: f32, y1: f32, x2: f32, y2: f32, color: (u8, u8, u8), lw: f32) {
    layer.set_outline_color(pdf_rgb(color));
    layer.set_outline_thickness(lw);
    layer.add_line(Line {
        points: vec![
            (Point::new(pt(x1), pt(y1)), false),
            (Point::new(pt(x2), pt(y2)), false),
        ],
        is_closed: false,
    });
}

#[allow(clippy::too_many_arguments)]
fn render_employee_page(
    layer: &PdfLayerReference,
    data: &MonthlyReportData,
    employee: &EmployeeReport,
    page_index: usize,
    total_pages: usize,
    emp_index: usize,
    total_emps: usize,
    fonts: &PdfFontPair,
    reg_measure: Option<&FontRef<'_>>,
    bold_measure: Option<&FontRef<'_>>,
    register_title: &str,
) {
    let left = 34.0f32;
    let right = PAGE_W_PT - 34.0f32;
    let content_width = right - left;
    let period_text = format!(
        "Period: {} to {}",
        data.period_start.format("%d-%m-%y"),
        data.period_end.format("%d-%m-%y")
    );

    let band_y = PAGE_H_PT - 78.0;
    pdf_draw_round_rect(layer, left, band_y, content_width, 44.0, 8.0, NAVY);
    layer.set_fill_color(pdf_rgb(WHITE));
    layer.use_text(register_title, 14.0, pt(left + 16.0), pt(band_y + 25.0), &fonts.bold_pdf);
    layer.use_text(&period_text, 8.5, pt(left + 16.0), pt(band_y + 11.0), &fonts.reg_pdf);

    let raw_name = if employee.name.is_empty() {
        "Employee"
    } else {
        &employee.name
    };
    let name = truncate_text_pt(bold_measure, raw_name, 19.0, content_width - 180.0);
    layer.set_fill_color(pdf_rgb(TEXT));
    layer.use_text(&name, 19.0, pt(left), pt(PAGE_H_PT - 116.0), &fonts.bold_pdf);

    layer.set_fill_color(pdf_rgb(MUTED));
    let emp_code = if employee.emp_code.is_empty() {
        "-"
    } else {
        &employee.emp_code
    };
    layer.use_text(
        format!("Employee Code: {emp_code}"),
        9.0,
        pt(left),
        pt(PAGE_H_PT - 135.0),
        &fonts.reg_pdf,
    );
    let emp_counter = format!("Employee {emp_index} of {total_emps}");
    let counter_w = measure_text_pt(reg_measure, &emp_counter, 9.0);
    layer.use_text(
        &emp_counter,
        9.0,
        pt(right - counter_w),
        pt(PAGE_H_PT - 135.0),
        &fonts.reg_pdf,
    );

    let table_top = PAGE_H_PT - 165.0;
    let header_h = 27.0f32;
    let footer_top = 66.0f32;
    let available_row_area = (table_top - footer_top - header_h).max(100.0);
    let row_h = (available_row_area / (employee.days.len().max(1) as f32)).min(18.0);
    let col_widths = [135.0f32, 100.0, 146.0, content_width - 381.0];
    let mut x_positions = Vec::with_capacity(5);
    x_positions.push(left);
    for w in col_widths {
        x_positions.push(x_positions.last().copied().unwrap() + w);
    }
    let headings = ["DATE", "WEEKDAY", "TIME IN", "TIME OUT"];

    pdf_draw_round_rect(layer, left, table_top - header_h, content_width, header_h, 5.0, BLUE);
    layer.set_fill_color(pdf_rgb(WHITE));
    for (idx, title) in headings.iter().enumerate() {
        let cx = (x_positions[idx] + x_positions[idx + 1]) * 0.5;
        let tw = measure_text_pt(bold_measure, title, 8.5);
        layer.use_text(*title, 8.5, pt(cx - tw * 0.5), pt(table_top - 17.0), &fonts.bold_pdf);
    }

    let mut y = table_top - header_h;
    for (row_index, day_rec) in employee.days.iter().enumerate() {
        y -= row_h;
        let fill = if day_rec.is_missing() {
            AMBER_FILL
        } else if row_index % 2 == 0 {
            WHITE
        } else {
            STRIPE
        };
        pdf_draw_rect(layer, left, y, content_width, row_h, Some(fill), None);
        pdf_draw_line(layer, left, y, right, y, BORDER, 0.35);
        layer.set_fill_color(pdf_rgb(TEXT));
        let values = [
            day_rec.date_str.as_str(),
            day_rec.weekday.as_str(),
            day_rec.time_in.as_str(),
            day_rec.time_out.as_str(),
        ];
        let text_y = y + ((row_h - 8.0) * 0.5).max(4.2);
        for (idx, val) in values.iter().enumerate() {
            let cx = (x_positions[idx] + x_positions[idx + 1]) * 0.5;
            let vw = measure_text_pt(reg_measure, val, 8.7);
            layer.use_text(*val, 8.7, pt(cx - vw * 0.5), pt(text_y), &fonts.reg_pdf);
        }
    }

    let table_bottom = y;
    pdf_draw_rect(
        layer,
        left,
        table_bottom,
        content_width,
        table_top - header_h - table_bottom,
        None,
        Some((BORDER, 0.55)),
    );
    for &x in &x_positions[1..x_positions.len() - 1] {
        pdf_draw_line(layer, x, table_bottom, x, table_top - header_h, BORDER, 0.55);
    }

    pdf_draw_line(layer, left, 48.0, right, 48.0, BORDER, 0.55);
    layer.set_fill_color(pdf_rgb(MUTED));
    let src_text = format!("Source: {}", truncate_chars(&data.source_label, 78));
    layer.use_text(&src_text, 7.2, pt(left), pt(34.0), &fonts.reg_pdf);
    let page_text = format!("Page {page_index} of {total_pages}");
    let pw = measure_text_pt(reg_measure, &page_text, 7.2);
    layer.use_text(&page_text, 7.2, pt(right - pw), pt(34.0), &fonts.reg_pdf);
}

pub fn export_employee_pdf(
    report: &MonthlyReportData,
    dest: &Path,
    employees_subset: Option<&[EmployeeReport]>,
    register_title: &str,
    app_title: &str,
) -> Result<usize> {
    let employees = employees_subset.unwrap_or(&report.employees);
    if employees.is_empty() {
        bail!(
            "No employees to export for {}-{:02}.",
            report.year,
            report.month
        );
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }

    let title = format!("{app_title} - {}-{:02}", report.year, report.month);
    let (doc, first_page, first_layer) =
        PdfDocument::new(&title, pt(PAGE_W_PT), pt(PAGE_H_PT), "Layer 1");
    let font_bytes = load_windows_arial_bytes();
    let pdf_fonts = register_pdf_fonts(&doc, &font_bytes)?;
    let reg_measure = font_bytes
        .regular
        .as_deref()
        .and_then(|b| FontRef::try_from_slice(b).ok());
    let bold_measure = font_bytes
        .bold
        .as_deref()
        .and_then(|b| FontRef::try_from_slice(b).ok());

    let total_emps = employees.len();
    for (idx, emp) in employees.iter().enumerate() {
        let page_index = idx + 1;
        let layer = if idx == 0 {
            doc.get_page(first_page).get_layer(first_layer)
        } else {
            let (p, l) = doc.add_page(pt(PAGE_W_PT), pt(PAGE_H_PT), "Layer 1");
            doc.get_page(p).get_layer(l)
        };
        render_employee_page(
            &layer,
            report,
            emp,
            page_index,
            total_emps,
            page_index,
            total_emps,
            &pdf_fonts,
            reg_measure.as_ref(),
            bold_measure.as_ref(),
            register_title,
        );
    }

    let file = File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    doc.save(&mut BufWriter::new(file))
        .with_context(|| format!("save PDF {}", dest.display()))?;
    Ok(total_emps)
}

pub fn export_combined_months_pdf(
    cfg: &AppConfig,
    months: &[(i32, u32)],
    dest: &Path,
    emp_codes_filter: Option<&std::collections::HashSet<String>>,
) -> Result<usize> {
    if months.is_empty() {
        bail!("No months selected for combined PDF export.");
    }

    let mut reports = Vec::with_capacity(months.len());
    for &(year, month) in months {
        reports.push(fetch_monthly_report(cfg, year, month)?);
    }

    let mut pages_plan: Vec<(&MonthlyReportData, &EmployeeReport, usize, usize)> = Vec::new();
    for report in &reports {
        let filtered: Vec<&EmployeeReport> = report
            .employees
            .iter()
            .filter(|e| emp_codes_filter.is_none_or(|set| set.contains(&e.emp_code)))
            .collect();
        let total_emps = filtered.len();
        for (idx, emp) in filtered.into_iter().enumerate() {
            pages_plan.push((report, emp, idx + 1, total_emps));
        }
    }

    if pages_plan.is_empty() {
        bail!("No employee records found for the selected months.");
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }

    let first = &reports[0];
    let last = &reports[reports.len() - 1];
    let title = if reports.len() == 1 {
        format!("{} - {}-{:02}", cfg.app_title, first.year, first.month)
    } else {
        format!(
            "{} - Bulk {}-{:02} to {}-{:02}",
            cfg.app_title, first.year, first.month, last.year, last.month
        )
    };
    let (doc, first_page, first_layer) =
        PdfDocument::new(&title, pt(PAGE_W_PT), pt(PAGE_H_PT), "Layer 1");
    let font_bytes = load_windows_arial_bytes();
    let pdf_fonts = register_pdf_fonts(&doc, &font_bytes)?;
    let reg_measure = font_bytes
        .regular
        .as_deref()
        .and_then(|b| FontRef::try_from_slice(b).ok());
    let bold_measure = font_bytes
        .bold
        .as_deref()
        .and_then(|b| FontRef::try_from_slice(b).ok());

    let total_pages = pages_plan.len();
    for (idx, (report, emp, emp_idx, total_emps)) in pages_plan.into_iter().enumerate() {
        let page_index = idx + 1;
        let layer = if idx == 0 {
            doc.get_page(first_page).get_layer(first_layer)
        } else {
            let (p, l) = doc.add_page(pt(PAGE_W_PT), pt(PAGE_H_PT), "Layer 1");
            doc.get_page(p).get_layer(l)
        };
        render_employee_page(
            &layer,
            report,
            emp,
            page_index,
            total_pages,
            emp_idx,
            total_emps,
            &pdf_fonts,
            reg_measure.as_ref(),
            bold_measure.as_ref(),
            &cfg.register_title,
        );
    }

    let file = File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    doc.save(&mut BufWriter::new(file))
        .with_context(|| format!("save PDF {}", dest.display()))?;
    Ok(total_pages)
}

fn csv_safe_field(field: &str) -> String {
    let trimmed = field.trim_start();
    let needs_quote = trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '@' | '\t' | '\r' | '\n') || (c == '-' && field != "-"))
        || field.starts_with(['\t', '\r', '\n']);
    if needs_quote {
        format!("'{field}")
    } else {
        field.to_string()
    }
}

pub fn export_employee_csv(report: &MonthlyReportData, dest: &Path) -> Result<usize> {
    if report.employees.is_empty() {
        bail!(
            "No employees to export for {}-{:02}.",
            report.year,
            report.month
        );
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;

    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temp CSV in {}", parent.display()))?;
    // UTF-8 BOM for Excel compatibility
    tmp.write_all(&[0xEF, 0xBB, 0xBF])?;

    let mut rows_written = 0usize;
    {
        let mut wtr = csv::WriterBuilder::new()
            .has_headers(false)
            .terminator(csv::Terminator::CRLF)
            .from_writer(tmp.as_file_mut());
        for (idx, emp) in report.employees.iter().enumerate() {
            if idx > 0 {
                wtr.write_record(std::iter::empty::<&str>())?;
            }
            wtr.write_record([
                "Employee Code".to_string(),
                csv_safe_field(&emp.emp_code),
                "Name".to_string(),
                csv_safe_field(&emp.name),
            ])?;
            wtr.write_record(["Date", "Weekday", "Time In", "Time Out"])?;
            for day_rec in &emp.days {
                wtr.write_record([
                    csv_safe_field(&day_rec.date_str),
                    csv_safe_field(&day_rec.weekday),
                    csv_safe_field(&day_rec.time_in),
                    csv_safe_field(&day_rec.time_out),
                ])?;
                rows_written += 1;
            }
        }
        wtr.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(dest)
        .map_err(|pe| pe.error)
        .with_context(|| format!("finalize CSV {}", dest.display()))?;
    Ok(rows_written)
}

fn draw_filled_round_rect(
    img: &mut RgbImage,
    x: i32,
    y_top: i32,
    w: i32,
    h: i32,
    r: i32,
    color: Rgb<u8>,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = r.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        draw_filled_rect_mut(img, Rect::at(x, y_top).of_size(w as u32, h as u32), color);
        return;
    }
    if w > 2 * r {
        draw_filled_rect_mut(
            img,
            Rect::at(x + r, y_top).of_size((w - 2 * r) as u32, h as u32),
            color,
        );
    }
    if h > 2 * r {
        draw_filled_rect_mut(
            img,
            Rect::at(x, y_top + r).of_size(r as u32, (h - 2 * r) as u32),
            color,
        );
        draw_filled_rect_mut(
            img,
            Rect::at(x + w - r, y_top + r).of_size(r as u32, (h - 2 * r) as u32),
            color,
        );
    }
    draw_filled_circle_mut(img, (x + r, y_top + r), r, color);
    draw_filled_circle_mut(img, (x + w - r - 1, y_top + r), r, color);
    draw_filled_circle_mut(img, (x + r, y_top + h - r - 1), r, color);
    draw_filled_circle_mut(img, (x + w - r - 1, y_top + h - r - 1), r, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_text_baseline(
    img: &mut RgbImage,
    color: Rgb<u8>,
    x_px: f32,
    baseline_y_px: f32,
    font: &FontRef<'_>,
    font_size_pt: f32,
    scale: f32,
    text: &str,
) {
    let px_scale = PxScale::from(font_size_pt * scale);
    let scaled = font.as_scaled(px_scale);
    let top_y = (baseline_y_px - scaled.ascent()).round() as i32;
    draw_text_mut(img, color, x_px.round() as i32, top_y, px_scale, font, text);
}

pub fn generate_daily_single_a4(cfg: &AppConfig, target_date: NaiveDate) -> Result<PathBuf> {
    let report = fetch_monthly_report(cfg, target_date.year(), target_date.month())?;
    let day_idx = (target_date.day() as usize).saturating_sub(1);
    let rows: Vec<(&str, &str, &str)> = report
        .employees
        .iter()
        .map(|emp| {
            if let Some(d) = emp.days.get(day_idx) {
                (emp.name.as_str(), d.time_in.as_str(), d.time_out.as_str())
            } else {
                (emp.name.as_str(), "-", "-")
            }
        })
        .collect();

    let export_dir = cfg.export_path();
    fs::create_dir_all(&export_dir)
        .with_context(|| format!("create {}", export_dir.display()))?;
    let jpg_path = export_dir.join(format!(
        "DailyAttendance_{}.jpg",
        target_date.format("%Y_%m_%d")
    ));

    let font_bytes = load_windows_arial_bytes();
    let reg_bytes = font_bytes
        .regular
        .as_deref()
        .context("Arial regular font (C:\\Windows\\Fonts\\arial.ttf) not found for JPG rendering")?;
    let bold_bytes = font_bytes
        .bold
        .as_deref()
        .context("Arial bold font (C:\\Windows\\Fonts\\arialbd.ttf) not found for JPG rendering")?;
    let reg_font = FontRef::try_from_slice(reg_bytes).context("parse arial.ttf")?;
    let bold_font = FontRef::try_from_slice(bold_bytes).context("parse arialbd.ttf")?;

    let dpi = cfg.daily_jpg_dpi.clamp(100, 300);
    let scale = dpi as f32 / 72.0;
    let img_w = (PAGE_W_PT * scale).round() as u32;
    let img_h = (PAGE_H_PT * scale).round() as u32;
    let mut img = RgbImage::from_pixel(img_w, img_h, img_rgb(WHITE));

    let to_px_x = |pt_x: f32| -> f32 { pt_x * scale };
    let to_px_y = |pt_y: f32| -> f32 { (PAGE_H_PT - pt_y) * scale };

    let left = 26.0f32;
    let right = PAGE_W_PT - 26.0f32;
    let cw = right - left;

    // Navy banner
    let band_y = PAGE_H_PT - 82.0;
    let band_h = 54.0;
    draw_filled_round_rect(
        &mut img,
        to_px_x(left).round() as i32,
        to_px_y(band_y + band_h).round() as i32,
        (cw * scale).round() as i32,
        (band_h * scale).round() as i32,
        (8.0 * scale).round() as i32,
        img_rgb(NAVY),
    );
    let daily_title = truncate_text_pt(
        Some(&bold_font),
        if cfg.daily_title.trim().is_empty() {
            "DAILY ATTENDANCE"
        } else {
            cfg.daily_title.trim()
        },
        20.0,
        cw - 32.0,
    );
    draw_text_baseline(
        &mut img,
        img_rgb(WHITE),
        to_px_x(left + 16.0),
        to_px_y(band_y + 29.0),
        &bold_font,
        20.0,
        scale,
        &daily_title,
    );
    let date_subtitle = format!("Date: {}", target_date.format("%d-%m-%Y (%A)"));
    draw_text_baseline(
        &mut img,
        img_rgb(WHITE),
        to_px_x(left + 16.0),
        to_px_y(band_y + 11.0),
        &reg_font,
        12.5,
        scale,
        &date_subtitle,
    );

    // Table geometry
    let table_top = PAGE_H_PT - 100.0;
    let header_h = 34.0f32;
    let footer_top = 24.0f32;
    let avail_h = (table_top - footer_top - header_h).max(140.0);
    let row_h = (avail_h / (rows.len().max(1) as f32)).min(46.0);
    let font_sz = (row_h * 0.44).min(15.5).max((row_h * 0.68).min(8.0)).max(5.0);

    let name_w = cw * 0.44;
    let time_w = (cw - name_w) * 0.5;
    let col_widths = [name_w, time_w, time_w];
    let x_pos = [left, left + col_widths[0], left + col_widths[0] + col_widths[1], right];
    let headings = ["EMPLOYEE NAME", "TIME IN", "TIME OUT"];

    draw_filled_round_rect(
        &mut img,
        to_px_x(left).round() as i32,
        to_px_y(table_top).round() as i32,
        (cw * scale).round() as i32,
        (header_h * scale).round() as i32,
        (6.0 * scale).round() as i32,
        img_rgb(BLUE),
    );
    let hdr_baseline = to_px_y(table_top - 21.5);
    draw_text_baseline(
        &mut img,
        img_rgb(WHITE),
        to_px_x(x_pos[0] + 14.0),
        hdr_baseline,
        &bold_font,
        12.5,
        scale,
        headings[0],
    );
    for idx in 1..=2 {
        let tw = measure_text_pt(Some(&bold_font), headings[idx], 12.5);
        let cx = (x_pos[idx] + x_pos[idx + 1]) * 0.5;
        draw_text_baseline(
            &mut img,
            img_rgb(WHITE),
            to_px_x(cx - tw * 0.5),
            hdr_baseline,
            &bold_font,
            12.5,
            scale,
            headings[idx],
        );
    }

    let mut y = table_top - header_h;
    if rows.is_empty() {
        y -= 42.0;
        let top_px = to_px_y(y + 42.0).round() as i32;
        let h_px = (42.0 * scale).round() as u32;
        draw_filled_rect_mut(
            &mut img,
            Rect::at(to_px_x(left).round() as i32, top_px).of_size((cw * scale).round() as u32, h_px),
            img_rgb(WHITE),
        );
        let msg = "No employee attendance records found.";
        let mw = measure_text_pt(Some(&reg_font), msg, 11.0);
        draw_text_baseline(
            &mut img,
            img_rgb(MUTED),
            to_px_x(left + cw * 0.5 - mw * 0.5),
            to_px_y(y + 16.0),
            &reg_font,
            11.0,
            scale,
            msg,
        );
    } else {
        for (r_idx, (name, t_in, t_out)) in rows.iter().enumerate() {
            let row_top_pt = y;
            y -= row_h;
            let fill = if *t_in == "-" || *t_out == "-" {
                AMBER_FILL
            } else if r_idx % 2 == 0 {
                WHITE
            } else {
                STRIPE
            };
            let top_px = to_px_y(row_top_pt).round() as i32;
            let bot_px = to_px_y(y).round() as i32;
            let h_px = (bot_px - top_px).max(1) as u32;
            draw_filled_rect_mut(
                &mut img,
                Rect::at(to_px_x(left).round() as i32, top_px).of_size((cw * scale).round() as u32, h_px),
                img_rgb(fill),
            );
            draw_line_segment_mut(
                &mut img,
                (to_px_x(left), to_px_y(y)),
                (to_px_x(right), to_px_y(y)),
                img_rgb(BORDER),
            );

            let text_y = y + ((row_h - font_sz * 0.72) * 0.5).max(0.5);
            let disp_name = truncate_text_pt(Some(&bold_font), name, font_sz, col_widths[0] - 22.0);
            draw_text_baseline(
                &mut img,
                img_rgb(TEXT),
                to_px_x(x_pos[0] + 14.0),
                to_px_y(text_y),
                &bold_font,
                font_sz,
                scale,
                &disp_name,
            );
            for (idx, val) in [(1, *t_in), (2, *t_out)] {
                let vw = measure_text_pt(Some(&reg_font), val, font_sz);
                let cx = (x_pos[idx] + x_pos[idx + 1]) * 0.5;
                draw_text_baseline(
                    &mut img,
                    img_rgb(TEXT),
                    to_px_x(cx - vw * 0.5),
                    to_px_y(text_y),
                    &reg_font,
                    font_sz,
                    scale,
                    val,
                );
            }
        }
    }

    let table_bottom = y;
    let tbl_top_px = to_px_y(table_top - header_h).round() as i32;
    let tbl_bot_px = to_px_y(table_bottom).round() as i32;
    draw_hollow_rect_mut(
        &mut img,
        Rect::at(to_px_x(left).round() as i32, tbl_top_px)
            .of_size((cw * scale).round() as u32, (tbl_bot_px - tbl_top_px).max(1) as u32),
        img_rgb(BORDER),
    );
    for &x in &x_pos[1..x_pos.len() - 1] {
        draw_line_segment_mut(
            &mut img,
            (to_px_x(x), to_px_y(table_bottom)),
            (to_px_x(x), to_px_y(table_top - header_h)),
            img_rgb(BORDER),
        );
    }

    let tmp = tempfile::NamedTempFile::new_in(&export_dir)
        .with_context(|| format!("create temp JPEG in {}", export_dir.display()))?;
    {
        let mut bw = BufWriter::new(tmp.as_file().try_clone()?);
        let quality = cfg.daily_jpg_quality.clamp(50, 100);
        let encoder = JpegEncoder::new_with_quality(&mut bw, quality);
        img.write_with_encoder(encoder)
            .with_context(|| format!("encode JPEG {}", jpg_path.display()))?;
        bw.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(&jpg_path)
        .map_err(|pe| pe.error)
        .with_context(|| format!("finalize JPEG {}", jpg_path.display()))?;

    Ok(jpg_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DayRecord;
    use chrono::NaiveDate;

    fn sample_report() -> MonthlyReportData {
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        MonthlyReportData {
            year: 2026,
            month: 12,
            period_start: d1,
            period_end: d2,
            employees: vec![EmployeeReport {
                emp_code: "101".to_string(),
                name: "Alice, \"Test\" Smith".to_string(),
                days: vec![
                    DayRecord {
                        day_date: d1,
                        date_str: "01-12-2026".to_string(),
                        weekday: "Tue".to_string(),
                        time_in: "09:00".to_string(),
                        time_out: "18:00".to_string(),
                        punch_count: 2,
                        raw_times: vec!["09:00".to_string(), "18:00".to_string()],
                        work_minutes: 540,
                    },
                    DayRecord {
                        day_date: d2,
                        date_str: "02-12-2026".to_string(),
                        weekday: "Wed".to_string(),
                        time_in: "09:15".to_string(),
                        time_out: "-".to_string(),
                        punch_count: 1,
                        raw_times: vec!["09:15".to_string()],
                        work_minutes: 0,
                    },
                ],
                present_days: 2,
                complete_days: 1,
                single_punch_days: 1,
                absent_days: 0,
                total_work_minutes: 540,
            }],
            source_label: "Test DB".to_string(),
            generated_at: d1.and_hms_opt(12, 0, 0).unwrap(),
        }
    }

    #[test]
    fn test_export_employee_pdf_and_csv() {
        let report = sample_report();
        let tmp = std::env::temp_dir().join("attendance_export_test");
        let _ = fs::create_dir_all(&tmp);
        let pdf_path = tmp.join("test_register.pdf");
        let csv_path = tmp.join("test_register.csv");

        let pages = export_employee_pdf(
            &report,
            &pdf_path,
            None,
            "MONTHLY ATTENDANCE REGISTER",
            "Attendance Register Pro",
        )
        .expect("export_employee_pdf");
        assert_eq!(pages, 1);
        let pdf_bytes = fs::read(&pdf_path).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-"));

        let rows = export_employee_csv(&report, &csv_path).expect("export_employee_csv");
        assert_eq!(rows, 2);
        let csv_bytes = fs::read(&csv_path).unwrap();
        assert!(csv_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let csv_text = String::from_utf8_lossy(&csv_bytes[3..]);
        assert!(csv_text.contains("\"Alice, \"\"Test\"\" Smith\""));

        let _ = fs::remove_dir_all(&tmp);
    }
}
