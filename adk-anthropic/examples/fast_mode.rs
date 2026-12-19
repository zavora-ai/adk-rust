//! Fast mode with the Anthropic Messages API.
//!
//! Fast mode delivers up to 2.5× higher output tokens per second on Claude
//! Opus 5.5, Fable 5.2 and Mythos 5.2 at twice the standard rates, and on
//! Claude Opus 5 as a research preview. The client adds the
//! `fast-mode-2026-02-01` beta header when `speed` is set.
//!
//! A fast-mode rate limit or a model without fast mode returns an error, and
//! the example reports it after the standard-speed baseline.
//!
//! Run: `ANTHROPIC_API_KEY=sk-... cargo run -p adk-anthropic --example fast_mode`

use adk_anthropic::{Anthropic, MessageCreateParams, Model, SpeedMode};
use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();

    let client = Anthropic::new(None)?;

    let prompt = "Write a detailed explanation of how TCP/IP works, covering the four layers, \
                  the three-way handshake, flow control, and congestion avoidance. \
                  Be thorough but concise.";

    // ── 1. Standard speed (baseline) ─────────────────────────────
    println!("=== Standard Speed (baseline) ===\n");

    let params = MessageCreateParams::simple(prompt, Model::claude_opus_5_5());

    let start = Instant::now();
    let r_std = client.send(params).await?;
    let std_elapsed = start.elapsed();

    let std_tokens = r_std.usage.output_tokens;
    let std_tps = std_tokens as f64 / std_elapsed.as_secs_f64();

    println!("Output tokens: {std_tokens}");
    println!("Time:          {:.2}s", std_elapsed.as_secs_f64());
    println!("Throughput:    {std_tps:.1} tokens/sec");
    print_preview(&r_std);

    // ── 2. Fast mode ─────────────────────────────────────────────
    println!("\n=== Fast Mode ===\n");

    let mut params = MessageCreateParams::simple(prompt, Model::claude_opus_5_5());
    params.speed = Some(SpeedMode::Fast);

    // Show the serialized speed field
    println!("Request includes: speed={}\n", serde_json::to_string(&params.speed)?);

    let start = Instant::now();
    match client.send(params).await {
        Ok(r_fast) => {
            let fast_elapsed = start.elapsed();
            let fast_tokens = r_fast.usage.output_tokens;
            let fast_tps = fast_tokens as f64 / fast_elapsed.as_secs_f64();

            println!("Output tokens: {fast_tokens}");
            println!("Time:          {:.2}s", fast_elapsed.as_secs_f64());
            println!("Throughput:    {fast_tps:.1} tokens/sec");
            print_preview(&r_fast);

            // ── Comparison ───────────────────────────────────────
            println!("\n=== Comparison ===\n");
            println!("Standard: {std_tps:.1} tok/s");
            println!("Fast:     {fast_tps:.1} tok/s");
            if fast_tps > std_tps {
                println!("Speedup:  {:.2}×", fast_tps / std_tps);
            }
        }
        Err(e) => {
            println!("Fast mode not available: {e}");
            println!("\nFast mode has its own rate limit; a 429 means that limit is spent.");
        }
    }

    Ok(())
}

fn print_preview(msg: &adk_anthropic::Message) {
    for block in &msg.content {
        if let Some(text) = block.as_text() {
            let preview: String = text.text.chars().take(150).collect();
            println!("\n\"{preview}...\"");
        }
    }
}
