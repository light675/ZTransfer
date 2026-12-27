// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust, zero-dependency ISO/IEC 18004 QR Code (Byte mode, ECC Level L, Versions 1–15)
//! SVG renderer for ZTransfer pairing URIs.

use crate::error::{CoreError, Result};

struct VersionSpec {
    version: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    align: &'static [usize],
}

// ISO/IEC 18004 Table 9 (ECC Level L) & Table E.1 (Alignment Pattern Centers), Versions 1..=15.
const SPECS: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        ec_per_block: 7,
        g1_blocks: 1,
        g1_data: 19,
        g2_blocks: 0,
        g2_data: 0,
        align: &[],
    },
    VersionSpec {
        version: 2,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 34,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 18],
    },
    VersionSpec {
        version: 3,
        ec_per_block: 15,
        g1_blocks: 1,
        g1_data: 55,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22],
    },
    VersionSpec {
        version: 4,
        ec_per_block: 20,
        g1_blocks: 1,
        g1_data: 80,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26],
    },
    VersionSpec {
        version: 5,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 108,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 30],
    },
    VersionSpec {
        version: 6,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 34],
    },
    VersionSpec {
        version: 7,
        ec_per_block: 20,
        g1_blocks: 2,
        g1_data: 78,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 97,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        ec_per_block: 30,
        g1_blocks: 2,
        g1_data: 116,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 2,
        g2_data: 69,
        align: &[6, 28, 50],
    },
    VersionSpec {
        version: 11,
        ec_per_block: 20,
        g1_blocks: 4,
        g1_data: 81,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 30, 54],
    },
    VersionSpec {
        version: 12,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 92,
        g2_blocks: 2,
        g2_data: 93,
        align: &[6, 32, 58],
    },
    VersionSpec {
        version: 13,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data: 107,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 34, 62],
    },
    VersionSpec {
        version: 14,
        ec_per_block: 30,
        g1_blocks: 3,
        g1_data: 115,
        g2_blocks: 1,
        g2_data: 116,
        align: &[6, 26, 46, 66],
    },
    VersionSpec {
        version: 15,
        ec_per_block: 22,
        g1_blocks: 5,
        g1_data: 87,
        g2_blocks: 1,
        g2_data: 88,
        align: &[6, 26, 48, 70],
    },
];

/// Render `payload` as a crisp, self-contained SVG QR code (ECC Level L, 4-module quiet zone).
pub fn render_qr_svg(payload: &str) -> Result<String> {
    let (size, modules) = encode_qr_matrix(payload.as_bytes())?;
    let quiet = 4usize;
    let total = size + quiet * 2;
    let mut path = String::with_capacity(size * size * 4);
    for r in 0..size {
        for c in 0..size {
            if modules[r * size + c] {
                let x = c + quiet;
                let y = r + quiet;
                path.push_str(&format!("M{x},{y}h1v1h-1z"));
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" shape-rendering=\"crispEdges\"><rect width=\"{total}\" height=\"{total}\" fill=\"#FFFFFF\"/><path d=\"{path}\" fill=\"#000000\"/></svg>"
    ))
}

/// Encode `data` into a square `(size, modules)` boolean QR matrix (row-major, `true` = dark).
pub fn encode_qr_matrix(data: &[u8]) -> Result<(usize, Vec<bool>)> {
    let spec = select_version(data.len())?;
    let total_data_cw = spec.g1_blocks * spec.g1_data + spec.g2_blocks * spec.g2_data;
    let data_cw = build_data_codewords(data, spec.version, total_data_cw);
    let interleaved = interleave_with_ec(&data_cw, spec);

    let size = spec.version * 4 + 17;
    let mut base = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    draw_function_patterns(spec, size, &mut base, &mut is_func);
    place_data_bits(size, &interleaved, &mut base, &is_func);

    // Evaluate masks 0..8 and pick the lowest penalty mask.
    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_grid = Vec::new();

    for mask in 0u8..8 {
        let mut grid = base.clone();
        apply_mask(size, mask, &mut grid, &is_func);
        draw_format_bits(size, mask, &mut grid);
        if spec.version >= 7 {
            draw_version_bits(spec.version, size, &mut grid);
        }
        let pen = compute_penalty(size, &grid);
        if pen < best_penalty {
            best_penalty = pen;
            best_mask = mask;
            best_grid = grid;
        }
    }
    let _ = best_mask;
    Ok((size, best_grid))
}

fn select_version(byte_len: usize) -> Result<&'static VersionSpec> {
    for spec in SPECS {
        let total_data = spec.g1_blocks * spec.g1_data + spec.g2_blocks * spec.g2_data;
        // Byte mode header: 4 bits mode + (8 or 16) bits length.
        let count_bits = if spec.version <= 9 { 8 } else { 16 };
        let capacity_bytes = (total_data * 8 - 4 - count_bits) / 8;
        if byte_len <= capacity_bytes {
            return Ok(spec);
        }
    }
    Err(CoreError::InvalidState(
        "二维码内容超过最大容量（支持最多 520 字节）".into(),
    ))
}

fn build_data_codewords(data: &[u8], version: usize, total_data_cw: usize) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::with_capacity(total_data_cw * 8);
    // Byte mode indicator: 0100
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    // Terminator (up to 4 zero bits)
    let max_bits = total_data_cw * 8;
    let term = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    // Pad to byte boundary
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut out = Vec::with_capacity(total_data_cw);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        out.push(byte);
    }
    let pad = [0xECu8, 0x11u8];
    let mut pad_idx = 0;
    while out.len() < total_data_cw {
        out.push(pad[pad_idx & 1]);
        pad_idx += 1;
    }
    out
}

fn push_bits(bits: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

fn interleave_with_ec(data_cw: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let gen = rs_generator(spec.ec_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::new();
    let mut ec_blocks: Vec<Vec<u8>> = Vec::new();
    let mut offset = 0usize;

    for _ in 0..spec.g1_blocks {
        let blk = &data_cw[offset..offset + spec.g1_data];
        offset += spec.g1_data;
        ec_blocks.push(rs_remainder(blk, &gen));
        data_blocks.push(blk);
    }
    for _ in 0..spec.g2_blocks {
        let blk = &data_cw[offset..offset + spec.g2_data];
        offset += spec.g2_data;
        ec_blocks.push(rs_remainder(blk, &gen));
        data_blocks.push(blk);
    }

    let max_data_len = spec.g1_data.max(spec.g2_data);
    let mut result =
        Vec::with_capacity(data_cw.len() + (spec.g1_blocks + spec.g2_blocks) * spec.ec_per_block);
    for i in 0..max_data_len {
        for blk in &data_blocks {
            if i < blk.len() {
                result.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ec_blocks {
            result.push(ec[i]);
        }
    }
    result
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // 0x11D mod 256
        }
        b >>= 1;
    }
    p
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for i in 0..poly.len() {
            next[i] ^= poly[i];
            next[i + 1] ^= gf_mul(poly[i], root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    // Strip leading 1 (monic polynomial)
    poly[1..].to_vec()
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        let last = rem.len() - 1;
        rem[last] = 0;
        for (r, &g) in rem.iter_mut().zip(gen.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

fn set_func(size: usize, r: usize, c: usize, dark: bool, grid: &mut [bool], is_func: &mut [bool]) {
    let idx = r * size + c;
    grid[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder(size: usize, top: usize, left: usize, grid: &mut [bool], is_func: &mut [bool]) {
    for dr in -1isize..=7 {
        for dc in -1isize..=7 {
            let r = top as isize + dr;
            let c = left as isize + dc;
            if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                continue;
            }
            let dist = dr.abs_diff(3).max(dc.abs_diff(3));
            let dark = dist != 2 && dist != 4;
            set_func(size, r as usize, c as usize, dark, grid, is_func);
        }
    }
}

fn draw_alignment(size: usize, cr: usize, cc: usize, grid: &mut [bool], is_func: &mut [bool]) {
    for dr in -2isize..=2 {
        for dc in -2isize..=2 {
            let dist = dr.unsigned_abs().max(dc.unsigned_abs());
            let dark = dist != 1;
            set_func(
                size,
                (cr as isize + dr) as usize,
                (cc as isize + dc) as usize,
                dark,
                grid,
                is_func,
            );
        }
    }
}

fn draw_function_patterns(
    spec: &VersionSpec,
    size: usize,
    grid: &mut [bool],
    is_func: &mut [bool],
) {
    // Timing patterns
    for i in 0..size {
        let dark = (i % 2) == 0;
        set_func(size, 6, i, dark, grid, is_func);
        set_func(size, i, 6, dark, grid, is_func);
    }
    // 3 Finder patterns + separators
    draw_finder(size, 0, 0, grid, is_func);
    draw_finder(size, 0, size - 7, grid, is_func);
    draw_finder(size, size - 7, 0, grid, is_func);

    // Alignment patterns
    for &r in spec.align {
        for &c in spec.align {
            // Skip overlaps with the three finder patterns
            if (r <= 8 && c <= 8) || (r <= 8 && c >= size - 9) || (r >= size - 9 && c <= 8) {
                continue;
            }
            draw_alignment(size, r, c, grid, is_func);
        }
    }

    // Reserve format info areas
    for i in 0..9 {
        if i != 6 {
            set_func(size, 8, i, false, grid, is_func);
            set_func(size, i, 8, false, grid, is_func);
        }
    }
    for i in 0..8 {
        set_func(size, 8, size - 1 - i, false, grid, is_func);
        set_func(size, size - 1 - i, 8, false, grid, is_func);
    }
    // Dark module
    set_func(size, size - 8, 8, true, grid, is_func);

    // Reserve version info areas (Versions >= 7)
    if spec.version >= 7 {
        for i in 0..6 {
            for j in 0..3 {
                set_func(size, i, size - 11 + j, false, grid, is_func);
                set_func(size, size - 11 + j, i, false, grid, is_func);
            }
        }
    }
}

fn place_data_bits(size: usize, codewords: &[u8], grid: &mut [bool], is_func: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut right = size as isize - 1;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for vert in 0..size {
            let r = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let c = (right - j) as usize;
                let idx = r * size + c;
                if !is_func[idx] {
                    let bit = if bit_idx < total_bits {
                        ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    grid[idx] = bit;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn apply_mask(size: usize, mask: u8, grid: &mut [bool], is_func: &[bool]) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => (r / 2 + c / 3) % 2 == 0,
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                7 => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                grid[idx] = !grid[idx];
            }
        }
    }
}

fn draw_format_bits(size: usize, mask: u8, grid: &mut [bool]) {
    // ECC Level L = 0b01
    let data = (0b01u32 << 3) | u32::from(mask);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    // First copy (around top-left finder)
    for i in 0..=5 {
        grid[i * size + 8] = ((bits >> i) & 1) != 0;
    }
    grid[7 * size + 8] = ((bits >> 6) & 1) != 0;
    grid[8 * size + 8] = ((bits >> 7) & 1) != 0;
    grid[8 * size + 7] = ((bits >> 8) & 1) != 0;
    for i in 9..15 {
        grid[8 * size + (14 - i)] = ((bits >> i) & 1) != 0;
    }

    // Second copy (top-right and bottom-left)
    for i in 0..8 {
        grid[8 * size + (size - 1 - i)] = ((bits >> i) & 1) != 0;
    }
    for i in 8..15 {
        grid[(size - 15 + i) * size + 8] = ((bits >> i) & 1) != 0;
    }
    grid[(size - 8) * size + 8] = true;
}

fn draw_version_bits(version: usize, size: usize, grid: &mut [bool]) {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        grid[b * size + a] = dark;
        grid[a * size + b] = dark;
    }
}

fn compute_penalty(size: usize, grid: &[bool]) -> u32 {
    let mut penalty = 0u32;
    // N1: 5+ consecutive same-color modules in rows/cols
    for r in 0..size {
        let mut run_color = grid[r * size];
        let mut run_len = 1u32;
        for c in 1..size {
            let color = grid[r * size + c];
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }
    for c in 0..size {
        let mut run_color = grid[c];
        let mut run_len = 1u32;
        for r in 1..size {
            let color = grid[r * size + c];
            if color == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = color;
                run_len = 1;
            }
        }
    }
    // N2: 2x2 blocks of same color
    for r in 0..(size - 1) {
        for c in 0..(size - 1) {
            let v = grid[r * size + c];
            if v == grid[r * size + c + 1]
                && v == grid[(r + 1) * size + c]
                && v == grid[(r + 1) * size + c + 1]
            {
                penalty += 3;
            }
        }
    }
    // N4: dark/light ratio balance
    let dark_count = grid.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let pct_diff = ((dark_count * 100 / total) - 50).abs();
    penalty += (pct_diff / 5) as u32 * 10;
    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_svg_for_typical_ztransfer_uri() {
        let uri = format!(
            "ztransfer://qr/v1?f={}&t={}&p=54321&a=192.168.1.100,10.0.0.5&n=Win11-PC&e=1800000000",
            "a".repeat(64),
            "b".repeat(64)
        );
        let svg = render_qr_svg(&uri).expect("QR SVG should render");
        assert!(svg.starts_with("<svg "));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("<path d=\"M"));
    }
}
