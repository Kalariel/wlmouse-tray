//! Review board: a PNG contact sheet of every icon state, for judging by eye.
//!
//! ```sh
//! WLMOUSE_BOARD_DIR=/some/dir cargo test board -- --ignored
//! ```
//!
//! Writes `board_x4_v2.png` (nearest-neighbour ×4, to see the pixels) and
//! `board_x1_v2.png` (actual size) to `$WLMOUSE_BOARD_DIR`, or `target/boards`.

use super::*;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

const SIZES: [u32; 4] = [22, 24, 32, 48];
const BACKGROUNDS: [(&str, Rgba); 2] = [
    ("DARK", [0x2A, 0x2E, 0x32, 0xFF]),
    ("LIGHT", [0xEF, 0xF0, 0xF1, 0xFF]),
];
const BOARD_BG: Rgba = [0x60, 0x63, 0x68, 0xFF];
const TEXT: Rgba = [0xF4, 0xF4, 0xF4, 0xFF];
const LABEL_SCALE: i32 = 3;
const PAD: i32 = 8;

fn cases() -> Vec<(String, IconState)> {
    let p = |level: Option<u8>, charging, asleep| IconState::Present {
        level,
        charging,
        asleep,
    };
    let levels = [5, 15, 42, 78, 100];
    let mut cases: Vec<(String, IconState)> = levels
        .iter()
        .map(|&l| (l.to_string(), p(Some(l), false, false)))
        .collect();
    cases.extend(
        levels
            .iter()
            .map(|&l| (format!("{l} CHARGING"), p(Some(l), true, false))),
    );
    cases.extend([
        ("42 ASLEEP".to_owned(), p(Some(42), false, true)),
        ("42 CHG ASLEEP".to_owned(), p(Some(42), true, true)),
        ("UNKNOWN".to_owned(), p(None, false, false)),
        ("NO MOUSE".to_owned(), IconState::Disconnected),
    ]);
    cases
}

/// 3×5 label font (board only).
fn label_glyph(c: char) -> [&'static str; 5] {
    match c {
        'A' => [".#.", "#.#", "###", "#.#", "#.#"],
        'B' => ["##.", "#.#", "##.", "#.#", "##."],
        'C' => [".##", "#..", "#..", "#..", ".##"],
        'D' => ["##.", "#.#", "#.#", "#.#", "##."],
        'E' => ["###", "#..", "##.", "#..", "###"],
        'F' => ["###", "#..", "##.", "#..", "#.."],
        'G' => [".##", "#..", "#.#", "#.#", ".##"],
        'H' => ["#.#", "#.#", "###", "#.#", "#.#"],
        'I' => ["###", ".#.", ".#.", ".#.", "###"],
        'K' => ["#.#", "#.#", "##.", "#.#", "#.#"],
        'L' => ["#..", "#..", "#..", "#..", "###"],
        'M' => ["#.#", "###", "###", "#.#", "#.#"],
        'N' => ["##.", "#.#", "#.#", "#.#", "#.#"],
        'O' => [".#.", "#.#", "#.#", "#.#", ".#."],
        'P' => ["##.", "#.#", "##.", "#..", "#.."],
        'R' => ["##.", "#.#", "##.", "#.#", "#.#"],
        'S' => [".##", "#..", ".#.", "..#", "##."],
        'T' => ["###", ".#.", ".#.", ".#.", ".#."],
        'U' => ["#.#", "#.#", "#.#", "#.#", "###"],
        'V' => ["#.#", "#.#", "#.#", "#.#", ".#."],
        'W' => ["#.#", "#.#", "###", "###", "#.#"],
        'X' => ["#.#", "#.#", ".#.", "#.#", "#.#"],
        'Y' => ["#.#", "#.#", ".#.", ".#.", ".#."],
        'Z' => ["###", "..#", ".#.", "#..", "###"],
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '1' => [".#.", "##.", ".#.", ".#.", "###"],
        '2' => ["###", "..#", "###", "#..", "###"],
        '3' => ["###", "..#", ".##", "..#", "###"],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "###", "..#", "###"],
        '6' => ["###", "#..", "###", "#.#", "###"],
        '7' => ["###", "..#", "..#", "..#", "..#"],
        '8' => ["###", "#.#", "###", "#.#", "###"],
        '9' => ["###", "#.#", "###", "..#", "###"],
        'x' => ["...", "#.#", ".#.", "#.#", "..."],
        _ => ["...", "...", "...", "...", "..."],
    }
}

fn label_width(text: &str) -> i32 {
    text.chars().count() as i32 * 4 * LABEL_SCALE
}

fn draw_label(p: &mut Pixmap, x: i32, y: i32, text: &str) {
    for (i, c) in text.chars().enumerate() {
        let gx = x + i as i32 * 4 * LABEL_SCALE;
        for (r, row) in label_glyph(c).iter().enumerate() {
            for (col, ch) in row.chars().enumerate() {
                if ch == '#' {
                    fill_rect(
                        p,
                        gx + col as i32 * LABEL_SCALE,
                        y + r as i32 * LABEL_SCALE,
                        LABEL_SCALE,
                        LABEL_SCALE,
                        TEXT,
                    );
                }
            }
        }
    }
}

fn fill_rect(p: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
    for yy in y..y + h {
        for xx in x..x + w {
            p.blend(xx, yy, c);
        }
    }
}

/// Nearest-neighbour upscale of `src` blended onto `dst` at (x, y).
fn blit(dst: &mut Pixmap, src: &Pixmap, x: i32, y: i32, scale: i32) {
    for sy in 0..src.height {
        for sx in 0..src.width {
            let c = src.pixel(sx, sy);
            if c[3] == 0 {
                continue;
            }
            fill_rect(
                dst,
                x + sx as i32 * scale,
                y + sy as i32 * scale,
                scale,
                scale,
                c,
            );
        }
    }
}

fn build_board(scale: i32) -> Pixmap {
    let cases = cases();
    let label_h = 5 * LABEL_SCALE;
    let label_col = cases.iter().map(|c| label_width(&c.0)).max().unwrap() + 2 * PAD;
    let max_icon = *SIZES.iter().max().unwrap() as i32 * scale;
    let col_w: Vec<i32> = BACKGROUNDS
        .iter()
        .flat_map(|_| {
            SIZES
                .iter()
                .map(|&s| (s as i32 * scale).max(label_width("48 LIGHT")) + 2 * PAD)
        })
        .collect();
    let row_h = max_icon.max(label_h) + 2 * PAD;
    let header_h = label_h + 2 * PAD;
    let spacing = 4;

    let width = label_col + col_w.iter().map(|w| w + spacing).sum::<i32>();
    let height = header_h + cases.len() as i32 * (row_h + spacing);
    let mut board = Pixmap::new(width as u32, height as u32);
    fill_rect(&mut board, 0, 0, width, height, BOARD_BG);

    let mut x = label_col;
    let mut col = 0;
    for (bg_name, bg) in BACKGROUNDS {
        for size in SIZES {
            let cw = col_w[col];
            let header = format!("{size} {bg_name}");
            draw_label(
                &mut board,
                x + (cw - label_width(&header)) / 2,
                PAD,
                &header,
            );
            for (row, (_, state)) in cases.iter().enumerate() {
                let y = header_h + row as i32 * (row_h + spacing);
                fill_rect(&mut board, x, y, cw, row_h, bg);
                let icon = render(state, size);
                let side = size as i32 * scale;
                blit(
                    &mut board,
                    &icon,
                    x + (cw - side) / 2,
                    y + (row_h - side) / 2,
                    scale,
                );
            }
            x += cw + spacing;
            col += 1;
        }
    }
    for (row, (name, _)) in cases.iter().enumerate() {
        let y = header_h + row as i32 * (row_h + spacing);
        draw_label(&mut board, PAD, y + (row_h - label_h) / 2, name);
    }
    board
}

fn save_png(p: &Pixmap, path: &PathBuf) {
    let file = File::create(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut enc = png::Encoder::new(BufWriter::new(file), p.width, p.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .unwrap()
        .write_image_data(&p.data)
        .unwrap();
}

#[test]
#[ignore = "writes PNG files; run explicitly to review the icon design"]
fn board() {
    let dir = std::env::var_os("WLMOUSE_BOARD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/boards"));
    std::fs::create_dir_all(&dir).unwrap();
    for scale in [4, 1] {
        let path = dir.join(format!("board_x{scale}_v2.png"));
        save_png(&build_board(scale), &path);
        println!("wrote {}", path.display());
    }
}
