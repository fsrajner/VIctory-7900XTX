//! The title's GPU watchdog, given more time (`VICTORY_WATCHDOG_S`).
//!
//! A thread of the title's wakes once a second and looks whether the frame
//! counter it watches has moved; after 30 seconds without a frame it calls the
//! title's fatal-error path, which ends the run (a write to address 0 with the
//! error's code). Under the layer a frame can take several seconds and, while
//! the world streams in, now and then more than 30 (most of it keeping host
//! copies of title memory current), so long runs ended there.
//!
//! With `VICTORY_WATCHDOG_S=<seconds>` the countdown's nine (re)loads in that
//! thread start at that many seconds instead of 30. Only for the retail build
//! the offsets are known for, and only if every one of them holds the stock
//! instruction; anything else leaves the image as it is, with a warning.
//! Unset: nothing changes.

use anyhow::{Context, Result};
use victory_loader::PreparedImage;

/// The retail Series X image these offsets belong to (BLAKE3 of the file).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The instructions that load the watchdog's countdown, by RVA, with their
/// opcode: `mov ebp, 30` (0xbd), `mov ebx, 30` (0xbb), `mov eax, 30` (0xb8).
const COUNTDOWNS: [(u32, u8); 9] = [
    (0x0221_5acc, 0xbd),
    (0x0221_5b3a, 0xbd),
    (0x0221_5b62, 0xbd),
    (0x0221_5bfd, 0xbd),
    (0x0221_5c64, 0xbb),
    (0x0221_5cde, 0xbd),
    (0x0221_5d06, 0xbd),
    (0x0221_5d67, 0xbd),
    (0x0221_5d78, 0xb8),
];

/// The stock countdown: 30 one-second ticks.
const STOCK_SECONDS: u32 = 30;

/// Raises the title's watchdog countdown if `VICTORY_WATCHDOG_S` asks for it.
pub(crate) fn apply(image: &mut PreparedImage) -> Result<()> {
    let Some(seconds) = std::env::var("VICTORY_WATCHDOG_S").ok().and_then(|v| v.trim().parse::<u32>().ok()) else {
        return Ok(());
    };
    if seconds <= STOCK_SECONDS {
        return Ok(());
    }
    if image.original_hash.to_hex().as_str() != RETAIL_BUILD {
        tracing::warn!("VICTORY_WATCHDOG_S: not the retail build the watchdog's offsets are known for; left as it is");
        return Ok(());
    }
    let stock = |opcode: u8| {
        let mut b = [opcode, 0, 0, 0, 0];
        b[1..].copy_from_slice(&STOCK_SECONDS.to_le_bytes());
        b
    };
    // Every site first: all or nothing.
    for &(rva, opcode) in &COUNTDOWNS {
        if *instruction(image, rva)? != stock(opcode) {
            tracing::warn!(rva = format_args!("{rva:#x}"), "VICTORY_WATCHDOG_S: the watchdog's code is not as expected; left as it is");
            return Ok(());
        }
    }
    for &(rva, _) in &COUNTDOWNS {
        instruction(image, rva)?[1..].copy_from_slice(&seconds.to_le_bytes());
    }
    tracing::info!(seconds, "the title's GPU watchdog waits this long for a frame (VICTORY_WATCHDOG_S; stock 30 s)");
    Ok(())
}

/// The five bytes of the instruction at `rva`.
fn instruction(image: &mut PreparedImage, rva: u32) -> Result<&mut [u8; 5]> {
    let offset = image.info.rva_to_file_offset(rva).context("watchdog offset outside the image")? as usize;
    image
        .bytes
        .get_mut(offset..offset + 5)
        .context("watchdog instruction past the image's end")?
        .try_into()
        .context("watchdog instruction length")
}
