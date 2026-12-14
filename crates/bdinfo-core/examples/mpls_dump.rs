//! Dump a `.mpls` playlist as a table.
//!
//! ```text
//! cargo run --example mpls_dump -- "D:/disc/BDMV/PLAYLIST/00001.mpls"
//! ```
//!
//! Prints the play items with their time windows, angles, chapters and declared
//! streams — the same values the original stores on `TSPlaylistFile` after
//! `Scan`. Compare against a C# build that prints `StreamClips`, `Chapters`,
//! `PlaylistStreams` and `TotalLength` at the end of `TSPlaylistFile.Scan`.
//!
//! Note that bitrates stay at zero here: they only appear once a stream file has
//! been demuxed against this playlist. See `ts_dump` for that half.

use std::process::ExitCode;

use bdinfo_core::mpls::Playlist;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: mpls_dump <file.mpls>");
        return ExitCode::from(2);
    };

    let playlist = match Playlist::parse_path(&path) {
        Ok(playlist) => playlist,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("file:   {}", playlist.name);
    println!("type:   {}", playlist.file_type);
    println!("mvc:    {}", playlist.mvc_base_view_r);
    println!("angles: {}", playlist.angle_count);
    println!(
        "length: {:.3} s (all angles {:.3} s)",
        playlist.total_length(),
        playlist.total_angle_length()
    );
    println!();

    println!(
        "{:<3}  {:<12}  {:<9}  {:<9}  {:<9}  {:<10}  CHAPTERS",
        "#", "CLIP", "ANGLE", "IN", "OUT", "REL-IN"
    );
    println!("{}", "-".repeat(84));
    for (index, clip) in playlist.clips.iter().enumerate() {
        let chapters = clip
            .chapters
            .iter()
            .map(|c| format!("{c:.3}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{:<3}  {:<12}  {:<9}  {:<9.3}  {:<9.3}  {:<10.3}  {}",
            index,
            clip.name,
            clip.angle_index,
            clip.time_in,
            clip.time_out,
            clip.relative_time_in,
            chapters
        );
    }

    println!();
    println!("chapters: {}", playlist.chapters.len());
    for (index, chapter) in playlist.chapters.iter().enumerate() {
        println!("  {index:>3}  {chapter:.3} s");
    }

    println!();
    println!("{:<6}  {:<26}  {:<6}  DESCRIPTION", "PID", "CODEC", "LANG");
    println!("{}", "-".repeat(84));
    for stream in playlist.playlist_streams.values() {
        println!(
            "{:<6}  {:<26}  {:<6}  {}",
            format!("0x{:04X}", stream.pid),
            stream.codec_name(),
            stream.language_code,
            stream.description(),
        );
    }

    ExitCode::SUCCESS
}
