// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded native title glyph rasterization for the existing CUDA compositor.
//! This is the shared title painter, not a video renderer.
use std::io::{Read, Write};

#[derive(serde::Deserialize)]
struct Request {
    width: u32,
    height: u32,
    style: concat_text::TitleStyle,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const INPUT_LIMIT: u64 = 1024 * 1024;
    let mut input = Vec::new();
    std::io::stdin().take(INPUT_LIMIT + 1).read_to_end(&mut input)?;
    if input.len() as u64 > INPUT_LIMIT {
        return Err("Native title request exceeds 1 MiB".into());
    }
    let request: Request = serde_json::from_slice(&input)?;
    if (request.width, request.height) != (1920, 1080)
        || request.style.content.len() > 256 * 1024
        || !(-1.0..=1.0).contains(&request.style.tracking)
    {
        return Err("Native title request is outside worker bounds".into());
    }
    let fonts = concat_text::Fonts::bundled();
    let rendered = concat_text::render(
        &fonts, &request.style, request.width, request.height,
    )?;
    std::io::stdout().lock().write_all(&rendered.png)?;
    Ok(())
}
