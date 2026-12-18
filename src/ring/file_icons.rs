use super::{Icon, rounded_rect};
use gtk::cairo::Context;
use std::f64::consts::TAU;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum FileIcon {
    Document,
    Pdf,
    Spreadsheet,
    Presentation,
    Image,
    Video,
    Audio,
    Archive,
    Config,
    Font,
    Package,
    Code,
    Rust,
    C,
    Cpp,
    CSharp,
    Python,
    JavaScript,
    TypeScript,
    Go,
    Java,
    Kotlin,
    Swift,
    Ruby,
    Shell,
    Html,
    Css,
}

/// Resolve regular files by suffix. Folder and Home icons are chosen by the caller.
pub(crate) fn for_path(path: &Path) -> Icon {
    use FileIcon::*;

    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return Icon::File;
    };
    let kind = match extension.to_ascii_lowercase().as_str() {
        "txt" | "md" | "markdown" | "rst" | "doc" | "docx" | "odt" | "rtf" | "log" => Document,
        "pdf" => Pdf,
        "csv" | "tsv" | "xls" | "xlsx" | "ods" => Spreadsheet,
        "ppt" | "pptx" | "odp" | "key" => Presentation,
        "jpg" | "jpeg" | "png" | "svg" | "svgz" | "webp" | "gif" | "bmp" | "ico" | "tif"
        | "tiff" | "avif" | "heic" | "heif" => Image,
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "mpeg" | "mpg" | "ogv" => Video,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "aiff" | "wma" => Audio,
        "gz" | "xz" | "zst" if arch_package(path) => Package,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" | "tbz" | "tbz2"
        | "txz" | "tzst" => Archive,
        "appimage" | "deb" | "rpm" | "flatpak" | "snap" | "apk" | "msi" | "exe" => Package,
        "toml" | "json" | "jsonc" | "yaml" | "yml" | "ini" | "conf" | "cfg" | "xml" => Config,
        "ttf" | "otf" | "woff" | "woff2" | "ttc" => Font,
        "rs" => Rust,
        "c" => C,
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" => Cpp,
        "cs" | "csx" => CSharp,
        "py" | "pyw" | "pyi" => Python,
        "js" | "jsx" | "mjs" | "cjs" => JavaScript,
        "ts" | "tsx" | "mts" | "cts" => TypeScript,
        "go" => Go,
        "java" => Java,
        "kt" | "kts" => Kotlin,
        "swift" => Swift,
        "rb" => Ruby,
        "sh" | "bash" | "zsh" | "fish" => Shell,
        "html" | "htm" => Html,
        "css" | "scss" | "sass" | "less" => Css,
        // A shared .h suffix does not identify a specific language.
        "h" | "asm" | "s" | "dart" | "ex" | "exs" | "fs" | "fsx" | "hs" | "jl" | "lua" | "m"
        | "mm" | "nim" | "php" | "pl" | "pm" | "r" | "scala" | "sql" | "vue" | "zig" => Code,
        _ => return Icon::File,
    };
    Icon::FileType(kind)
}

fn arch_package(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.as_encoded_bytes().last_chunk::<8>())
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".pkg.tar"))
}

/// Append the approved outline to the same 24 × 24 path as the ring's other glyphs.
pub(super) fn draw(cr: &Context, kind: FileIcon) {
    match kind {
        FileIcon::Document => document(cr),
        FileIcon::Pdf => pdf(cr),
        FileIcon::Spreadsheet => spreadsheet(cr),
        FileIcon::Presentation => slides(cr),
        FileIcon::Image => landscape(cr),
        FileIcon::Video => video(cr),
        FileIcon::Audio => audio(cr),
        FileIcon::Archive => archive(cr),
        FileIcon::Config => sliders(cr),
        FileIcon::Font => font(cr),
        FileIcon::Package => package(cr),
        FileIcon::Code => code(cr),
        FileIcon::Rust => rust(cr),
        FileIcon::C => c(cr),
        FileIcon::Cpp => cpp(cr),
        FileIcon::CSharp => csharp(cr),
        FileIcon::Python => python(cr),
        FileIcon::JavaScript => javascript(cr),
        FileIcon::TypeScript => typescript(cr),
        FileIcon::Go => go(cr),
        FileIcon::Java => java(cr),
        FileIcon::Kotlin => kotlin(cr),
        FileIcon::Swift => swift(cr),
        FileIcon::Ruby => ruby(cr),
        FileIcon::Shell => terminal(cr),
        FileIcon::Html => html_tag(cr),
        FileIcon::Css => css(cr),
    }
}

fn polyline(cr: &Context, points: &[(f64, f64)]) {
    let Some((&(x, y), rest)) = points.split_first() else {
        return;
    };
    cr.move_to(x, y);
    for &(x, y) in rest {
        cr.line_to(x, y);
    }
}

pub(super) fn page_outline(cr: &Context) {
    cr.move_to(6.0, 2.8);
    cr.line_to(13.5, 2.8);
    cr.line_to(19.4, 8.8);
    cr.line_to(19.4, 19.5);
    cr.curve_to(19.4, 20.5, 18.5, 21.2, 17.6, 21.2);
    cr.line_to(6.1, 21.2);
    cr.curve_to(5.0, 21.2, 4.5, 20.4, 4.5, 19.4);
    cr.line_to(4.5, 4.4);
    cr.curve_to(4.5, 3.4, 5.1, 2.8, 6.0, 2.8);
    cr.close_path();
    polyline(cr, &[(13.4, 3.3), (13.4, 9.1), (18.8, 9.1)]);
}

fn document(cr: &Context) {
    page_outline(cr);
    polyline(cr, &[(8.0, 12.5), (15.8, 12.5)]);
    polyline(cr, &[(8.0, 16.3), (13.2, 16.3)]);
}

fn pdf(cr: &Context) {
    page_outline(cr);
    polyline(
        cr,
        &[
            (9.0, 11.9),
            (15.0, 11.9),
            (15.0, 18.0),
            (12.0, 15.9),
            (9.0, 18.0),
            (9.0, 11.9),
        ],
    );
    cr.close_path();
}

fn spreadsheet(cr: &Context) {
    rounded_rect(cr, 3.0, 4.5, 18.0, 15.0, 2.4);
    polyline(cr, &[(3.4, 9.6), (20.6, 9.6)]);
    polyline(cr, &[(3.4, 14.5), (20.6, 14.5)]);
    polyline(cr, &[(9.0, 9.6), (9.0, 19.1)]);
    polyline(cr, &[(15.0, 9.6), (15.0, 19.1)]);
}

fn slides(cr: &Context) {
    rounded_rect(cr, 3.0, 3.5, 18.0, 12.8, 2.4);
    polyline(cr, &[(9.3, 10.1), (9.3, 12.5)]);
    polyline(cr, &[(14.7, 7.5), (14.7, 12.5)]);
    polyline(cr, &[(12.0, 16.6), (12.0, 20.6)]);
    polyline(cr, &[(8.9, 20.6), (15.1, 20.6)]);
}

fn video(cr: &Context) {
    rounded_rect(cr, 2.8, 5.0, 18.4, 14.0, 2.6);
    polyline(cr, &[(10.3, 8.7), (15.6, 12.0), (10.3, 15.3)]);
    cr.close_path();
}

fn audio(cr: &Context) {
    polyline(cr, &[(9.4, 17.5), (9.4, 6.6), (19.8, 4.5), (19.8, 15.3)]);
    polyline(cr, &[(9.4, 9.7), (19.8, 7.6)]);
    cr.move_to(9.4, 17.5);
    cr.curve_to(9.4, 18.9, 8.0, 20.2, 6.2, 20.2);
    cr.curve_to(4.7, 20.2, 3.7, 19.5, 3.7, 18.4);
    cr.curve_to(3.7, 16.9, 5.1, 15.8, 6.9, 15.8);
    cr.curve_to(8.3, 15.8, 9.4, 16.4, 9.4, 17.5);
    cr.close_path();
    cr.move_to(19.8, 15.3);
    cr.curve_to(19.8, 16.7, 18.4, 18.0, 16.6, 18.0);
    cr.curve_to(15.1, 18.0, 14.1, 17.3, 14.1, 16.2);
    cr.curve_to(14.1, 14.7, 15.5, 13.6, 17.3, 13.6);
    cr.curve_to(18.7, 13.6, 19.8, 14.2, 19.8, 15.3);
    cr.close_path();
}

fn archive(cr: &Context) {
    rounded_rect(cr, 4.0, 3.2, 16.0, 17.6, 2.4);
    polyline(cr, &[(10.6, 6.1), (12.9, 6.1)]);
    polyline(cr, &[(12.1, 8.9), (14.4, 8.9)]);
    polyline(cr, &[(10.6, 11.7), (12.9, 11.7)]);
    rounded_rect(cr, 10.2, 14.7, 3.9, 3.4, 0.9);
}

fn font(cr: &Context) {
    polyline(cr, &[(3.1, 18.1), (7.8, 5.9), (12.4, 18.1)]);
    polyline(cr, &[(4.8, 13.7), (10.8, 13.7)]);
    rounded_rect(cr, 14.8, 11.5, 6.2, 6.6, 3.05);
    polyline(cr, &[(21.0, 11.2), (21.0, 18.1)]);
}

fn package(cr: &Context) {
    cr.move_to(10.9, 3.6);
    cr.curve_to(11.6, 3.2, 12.4, 3.2, 13.1, 3.6);
    cr.line_to(19.2, 7.0);
    cr.curve_to(20.0, 7.5, 20.4, 8.2, 20.4, 9.1);
    cr.line_to(20.4, 14.9);
    cr.curve_to(20.4, 15.8, 20.0, 16.5, 19.2, 17.0);
    cr.line_to(13.1, 20.4);
    cr.curve_to(12.4, 20.8, 11.6, 20.8, 10.9, 20.4);
    cr.line_to(4.8, 17.0);
    cr.curve_to(4.0, 16.5, 3.6, 15.8, 3.6, 14.9);
    cr.line_to(3.6, 9.1);
    cr.curve_to(3.6, 8.2, 4.0, 7.5, 4.8, 7.0);
    cr.close_path();
    polyline(cr, &[(4.4, 7.8), (12.0, 12.3), (19.6, 7.8)]);
    polyline(cr, &[(12.0, 12.3), (12.0, 20.4)]);
    polyline(cr, &[(8.0, 5.3), (15.8, 9.8)]);
}

fn code(cr: &Context) {
    polyline(cr, &[(7.5, 7.6), (3.0, 12.0), (7.5, 16.4)]);
    polyline(cr, &[(16.5, 7.6), (21.0, 12.0), (16.5, 16.4)]);
    polyline(cr, &[(14.5, 5.7), (9.5, 18.3)]);
}

fn rust(cr: &Context) {
    cr.new_sub_path();
    for tooth in 0..8 {
        for (offset, radius) in [(-0.32, 8.6), (-0.18, 10.1), (0.18, 10.1), (0.32, 8.6)] {
            let angle = f64::from(tooth) * TAU / 8.0 + offset;
            cr.line_to(12.0 + radius * angle.cos(), 12.0 + radius * angle.sin());
        }
    }
    cr.close_path();
    polyline(cr, &[(9.0, 16.5), (9.0, 7.5), (12.7, 7.5)]);
    cr.curve_to(16.1, 7.5, 16.1, 12.1, 12.7, 12.1);
    cr.line_to(9.0, 12.1);
    polyline(cr, &[(12.3, 12.1), (15.5, 16.5)]);
}

fn c(cr: &Context) {
    c_shape(cr, 5.3, 5.6, 13.0, 12.8);
}

fn c_shape(cr: &Context, x: f64, y: f64, width: f64, height: f64) {
    cr.move_to(x + width, y + 0.13 * height);
    cr.curve_to(
        x + width * 0.38,
        y - 0.2 * height,
        x,
        y + 0.14 * height,
        x,
        y + 0.5 * height,
    );
    cr.curve_to(
        x,
        y + 0.86 * height,
        x + width * 0.38,
        y + 1.2 * height,
        x + width,
        y + 0.87 * height,
    );
}

fn cpp(cr: &Context) {
    c_shape(cr, 2.8, 6.0, 6.5, 12.0);
    for x in [13.7, 19.9] {
        polyline(cr, &[(x - 1.9, 12.0), (x + 1.9, 12.0)]);
        polyline(cr, &[(x, 9.8), (x, 14.2)]);
    }
}

fn csharp(cr: &Context) {
    c_shape(cr, 3.0, 6.0, 7.0, 12.0);
    polyline(cr, &[(14.4, 17.0), (16.1, 7.0)]);
    polyline(cr, &[(18.2, 17.0), (19.9, 7.0)]);
    polyline(cr, &[(13.3, 10.1), (21.5, 10.1)]);
    polyline(cr, &[(12.6, 14.0), (20.8, 14.0)]);
}

fn python(cr: &Context) {
    polyline(cr, &[(4.0, 17.8), (4.0, 5.9), (8.3, 5.9)]);
    cr.curve_to(12.8, 5.9, 12.8, 12.2, 8.3, 12.2);
    cr.line_to(4.0, 12.2);
    polyline(cr, &[(13.1, 10.5), (17.1, 17.1)]);
    polyline(cr, &[(20.8, 10.5), (15.1, 20.6)]);
}

fn letter_s(cr: &Context, x: f64) {
    cr.move_to(x + 6.7, 7.5);
    cr.curve_to(x + 4.5, 4.8, x, 6.4, x, 9.0);
    cr.curve_to(x, 12.3, x + 7.1, 11.6, x + 7.1, 15.1);
    cr.curve_to(x + 7.1, 18.3, x + 2.0, 19.2, x - 0.2, 16.5);
}

fn javascript(cr: &Context) {
    polyline(cr, &[(5.6, 6.1), (9.1, 6.1), (9.1, 14.5)]);
    cr.curve_to(9.1, 18.5, 5.0, 19.0, 3.4, 16.6);
    letter_s(cr, 13.1);
}

fn typescript(cr: &Context) {
    polyline(cr, &[(2.9, 6.1), (11.4, 6.1)]);
    polyline(cr, &[(7.15, 6.1), (7.15, 17.8)]);
    letter_s(cr, 13.8);
}

fn go(cr: &Context) {
    c_shape(cr, 2.8, 5.8, 8.0, 12.4);
    polyline(cr, &[(7.2, 12.7), (10.8, 12.7), (10.8, 16.6)]);
    rounded_rect(cr, 14.1, 9.4, 7.0, 8.4, 3.5);
}

fn java(cr: &Context) {
    polyline(cr, &[(5.0, 9.2), (15.8, 9.2), (15.8, 13.7)]);
    cr.curve_to(15.8, 16.5, 13.7, 18.8, 10.4, 18.8);
    cr.curve_to(7.1, 18.8, 5.0, 16.5, 5.0, 13.7);
    cr.close_path();
    cr.move_to(16.0, 10.3);
    cr.curve_to(21.3, 9.7, 21.3, 15.7, 15.7, 15.7);
    cr.move_to(10.3, 6.8);
    cr.curve_to(10.0, 5.5, 12.8, 5.0, 12.5, 3.4);
    polyline(cr, &[(3.3, 21.0), (18.0, 21.0)]);
}

fn kotlin(cr: &Context) {
    polyline(cr, &[(6.6, 5.4), (6.6, 18.6)]);
    polyline(cr, &[(17.6, 5.4), (6.6, 13.4), (17.6, 18.6)]);
}

fn swift(cr: &Context) {
    cr.move_to(3.2, 8.8);
    cr.curve_to(8.9, 12.8, 11.0, 13.4, 14.9, 13.8);
    cr.curve_to(15.7, 11.8, 15.3, 8.6, 12.3, 4.4);
    cr.curve_to(17.2, 7.0, 19.4, 11.1, 18.6, 14.9);
    cr.curve_to(20.3, 16.2, 20.7, 17.8, 20.6, 19.2);
    cr.curve_to(18.9, 17.5, 17.1, 17.2, 15.6, 18.2);
    cr.curve_to(11.6, 20.1, 6.3, 18.1, 3.2, 14.4);
}

fn ruby(cr: &Context) {
    polyline(
        cr,
        &[
            (3.0, 9.0),
            (7.0, 4.8),
            (17.0, 4.8),
            (21.0, 9.0),
            (12.0, 19.9),
        ],
    );
    cr.close_path();
    polyline(cr, &[(3.0, 9.0), (21.0, 9.0)]);
    polyline(cr, &[(8.8, 9.0), (12.0, 19.9), (15.2, 9.0)]);
}

fn html_tag(cr: &Context) {
    polyline(cr, &[(9.1, 6.7), (3.1, 12.0), (9.1, 17.3)]);
    polyline(cr, &[(14.9, 6.7), (20.9, 12.0), (14.9, 17.3)]);
}

fn css(cr: &Context) {
    cr.move_to(9.0, 4.5);
    cr.curve_to(4.6, 4.5, 6.9, 10.7, 3.8, 12.0);
    cr.curve_to(6.9, 13.3, 4.6, 19.5, 9.0, 19.5);
    cr.move_to(15.0, 4.5);
    cr.curve_to(19.4, 4.5, 17.1, 10.7, 20.2, 12.0);
    cr.curve_to(17.1, 13.3, 19.4, 19.5, 15.0, 19.5);
    polyline(cr, &[(11.2, 12.0), (12.8, 12.0)]);
}

pub(super) fn terminal(cr: &Context) {
    rounded_rect(cr, 3.0, 4.2, 18.0, 15.6, 2.6);
    cr.move_to(7.5, 9.2);
    cr.line_to(11.0, 12.0);
    cr.line_to(7.5, 14.8);
    cr.move_to(12.5, 14.8);
    cr.line_to(16.8, 14.8);
}

pub(super) fn sliders(cr: &Context) {
    cr.move_to(4.0, 7.0);
    cr.line_to(8.2, 7.0);
    cr.move_to(13.0, 7.0);
    cr.line_to(20.0, 7.0);
    cr.new_sub_path();
    cr.arc(10.6, 7.0, 2.3, 0.0, TAU);

    cr.move_to(4.0, 12.0);
    cr.line_to(13.2, 12.0);
    cr.move_to(18.0, 12.0);
    cr.line_to(20.0, 12.0);
    cr.new_sub_path();
    cr.arc(15.6, 12.0, 2.3, 0.0, TAU);

    cr.move_to(4.0, 17.0);
    cr.line_to(6.8, 17.0);
    cr.move_to(11.6, 17.0);
    cr.line_to(20.0, 17.0);
    cr.new_sub_path();
    cr.arc(9.2, 17.0, 2.3, 0.0, TAU);
}

pub(super) fn landscape(cr: &Context) {
    // Framed picture with mountain ridge & sun dot.
    rounded_rect(cr, 3.4, 4.4, 17.2, 15.2, 2.6);
    cr.new_sub_path();
    cr.arc(8.4, 9.0, 1.5, 0.0, TAU);
    cr.move_to(4.2, 17.4);
    cr.line_to(9.8, 12.0);
    cr.line_to(13.2, 15.2);
    cr.line_to(15.6, 12.8);
    cr.line_to(19.8, 17.4);
}
