//! Dump a `.clpi` clip information file as a table.
//!
//! The columns line up with what the C# build prints under `#if DEBUG` in
//! `TSStreamClipFile.Scan`, so the two can be diffed directly:
//!
//! ```text
//! cargo run --example clpi_dump -- "D:/disc/BDMV/CLIPINF/00001.clpi"
//! ```
//!
//! This is the stage-② acceptance tool: point it at a real disc and compare
//! against the debug output of the original build.

use bdinfo_core::clpi::ClipInfo;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: clpi_dump <file.clpi>");
        std::process::exit(2);
    };

    let clip = ClipInfo::parse_path(&path)?;

    println!("file: {path}");
    println!("type: {}", clip.file_type);
    println!();
    println!(
        "{:<6}  {:<4}  {:<26}  {:<14}  DESCRIPTION",
        "PID", "LANG", "CODEC", "TYPE"
    );
    println!("{}", "-".repeat(96));

    for stream in clip.streams.values() {
        println!(
            "{:<6}  {:<4}  {:<26}  {:<14}  {}",
            format!("0x{:04X}", stream.pid),
            stream.language_code,
            stream.codec_name(),
            format!("{:?}", stream.stream_type),
            stream.description(),
        );
    }

    println!();
    println!(
        "{} stream(s): {} video, {} audio",
        clip.streams.len(),
        clip.video_streams().count(),
        clip.audio_streams().count()
    );

    Ok(())
}
