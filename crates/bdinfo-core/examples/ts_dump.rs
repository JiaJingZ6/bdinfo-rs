//! Dump per-PID demux counters from a `.m2ts` file.
//!
//! ```text
//! cargo run --release --example ts_dump -- "D:/disc/BDMV/STREAM/00001.m2ts"
//! cargo run --release --example ts_dump -- --full "D:/disc/.../00001.m2ts"
//! cargo run --release --example ts_dump -- --diag "D:/disc/.../00001.m2ts"
//! ```
//!
//! `--diag` prints one line per `TSStreamDiagnostics` entry — the sampling
//! windows the CHAPTERS table is built from — including the codec tag, and
//! therefore needs a real codec probe.
//! The three columns are exactly what `TSStream.PacketCount`, `TSStream.
//! PayloadBytes` and `TSStream.PacketSize` hold after the original finishes
//! `TSStreamFile.Scan`.
//!
//! # Producing the C# baseline
//!
//! `Scan` returns immediately when the playlist list is empty, so instrument it
//! by relaxing that guard and appending a dump at the end of the method:
//!
//! ```csharp
//! // was: if (playlists == null || playlists.Count == 0) return;
//! if (playlists == null) return;
//!
//! // ... end of Scan(), after the trailing UpdateStreamBitrates loop:
//! foreach (var s in Streams.Values)
//! {
//!     Console.WriteLine($"{s.PID:X4} {s.PacketCount} {s.PayloadBytes} {s.PacketSize}");
//! }
//! ```
//!
//! Call it with an empty `List<TSPlaylistFile>()` and `isFullScan: true`, then
//! diff against this tool with `--full`. Both sides then read to end of file and
//! the numbers must match exactly.

use std::process::ExitCode;

use bdinfo_core::codec::StdProbe;
use bdinfo_core::demux::{demux_path, demux_with_probe, DemuxOptions, PlaylistSet};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut full = false;
    let mut diag = false;
    let mut path = None;

    for arg in args.by_ref() {
        match arg.as_str() {
            "--full" | "-f" => full = true,
            "--diag" | "-d" => {
                diag = true;
                full = true;
            }
            other => path = Some(other.to_string()),
        }
    }

    let Some(path) = path else {
        eprintln!("usage: ts_dump [--full] [--diag] <file.m2ts>");
        return ExitCode::from(2);
    };

    if diag {
        return dump_diagnostics(&path);
    }

    let result = match demux_path(&path, DemuxOptions { full_scan: full }) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("file:   {path}");
    println!("size:   {} bytes", result.size);
    println!("length: {:.3} s", result.length_seconds);
    println!();
    println!(
        "{:<6}  {:<26}  {:>10}  {:>14}  {:>14}  {:>6}",
        "PID", "CODEC", "PACKETS", "PAYLOAD", "PACKET SIZE", "SAMPLES"
    );
    println!("{}", "-".repeat(88));

    for stream in result.streams.values() {
        let samples = result
            .diagnostics
            .get(&stream.pid)
            .map_or(0, std::vec::Vec::len);
        println!(
            "{:<6}  {:<26}  {:>10}  {:>14}  {:>14}  {:>6}",
            format!("0x{:04X}", stream.pid),
            stream.codec_name(),
            stream.packet_count,
            stream.payload_bytes,
            stream.packet_size(),
            samples,
        );
    }

    println!();
    let packets: u64 = result.streams.values().map(|s| s.packet_count).sum();
    let payload: u64 = result.streams.values().map(|s| s.payload_bytes).sum();
    println!(
        "{} stream(s), {packets} accounted packets, {payload} payload bytes",
        result.streams.len()
    );

    ExitCode::SUCCESS
}

/// One line per diagnostic window, matching the format the C# dumper prints.
fn dump_diagnostics(path: &str) -> ExitCode {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let probe = StdProbe::new(true);
    let result = match demux_with_probe(
        &mut file,
        PlaylistSet::default(),
        probe,
        DemuxOptions { full_scan: true },
    ) {
        Ok(result) => result,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    for (pid, samples) in &result.diagnostics {
        for (index, sample) in samples.iter().enumerate() {
            println!(
                "0x{pid:04X} {index:>5} {:.6} {:.6} {} {} {}",
                sample.marker,
                sample.interval,
                sample.bytes,
                sample.packets,
                sample.tag.as_deref().unwrap_or("-"),
            );
        }
    }

    ExitCode::SUCCESS
}
