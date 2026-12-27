// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Render synthetic payloads for an independent QR reader. No credentials.
use ztransfer_core::qr_svg::render_qr_svg;

fn main() {
    let seed = "ZTransfer-interop.1_2345";
    for len in [
        10, 24, 40, 65, 90, 116, 145, 180, 216, 255, 300, 345, 409, 450, 505,
    ] {
        let data = seed.repeat(len / seed.len() + 1);
        let content = &data[..len];
        println!("{content}\t{}", render_qr_svg(content).unwrap());
    }
    for i in 0..12 {
        let content = ztransfer_core::qr_pair::encode_qr_uri(
            &format!("{i:064x}"),
            &"0".repeat(64),
            47442,
            &["192.168.0.3".into(), "10.0.0.2".into()],
            &"测试电脑".repeat(1 + i % 4),
            2_000_000_000 + i as i64,
        );
        println!("{content}\t{}", render_qr_svg(&content).unwrap());
    }
    let endpoints: Vec<_> = (201..=206).map(|i| format!("192.168.234.{i}")).collect();
    for (index, label) in ["我的电脑".repeat(8), "📱".repeat(32), "A/%?&松".repeat(6)]
        .iter()
        .enumerate()
    {
        let content = ztransfer_core::qr_pair::encode_offer_uri(
            &format!("{:064x}", index + 20),
            &"0".repeat(64),
            65535,
            &endpoints,
            label,
            2_000_000_000,
        );
        println!("{content}\t{}", render_qr_svg(&content).unwrap());
    }
}
