// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Local integration-test adapter. Pass JSON ["command", "payload"] over stdin.
//! Use ephemeral test directories only. Replies can contain ephemeral pairing
//! credentials, so never log stdout. No extra TCP control endpoint is opened.
use std::io::{self, BufRead, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for line in io::stdin().lock().lines() {
        let (command, payload): (String, String) = serde_json::from_str(&line?)?;
        #[cfg(windows)]
        if command == "emulator_hotspot" {
            let result = match ztransfer_napi::emulator_hotspot(&payload) {
                Ok(val) => serde_json::json!({"ok":true,"data":val}),
                Err(_) => serde_json::json!({"ok":false,"error":"lab invitation unavailable"}),
            };
            println!("{result}");
            io::stdout().flush()?;
            continue;
        }
        let response = ztransfer_napi::invoke_json(&command, &payload);
        println!("{response}");
        io::stdout().flush()?;
    }
    Ok(())
}
