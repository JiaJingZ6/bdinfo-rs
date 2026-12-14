//! Inspect a UDF image's virtual file tree.
//!
//!     cargo run -p bdinfo-core --example udf_dump -- <image.iso> [prefix]

use std::env;
use std::process::ExitCode;

use bdinfo_core::udf::UdfImage;

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: udf_dump <image.iso> [path-prefix]");
        return ExitCode::from(2);
    };
    let prefix = args.next().unwrap_or_default().to_uppercase();

    let image = match UdfImage::open(&path) {
        Ok(image) => image,
        Err(err) => {
            eprintln!("udf_dump: {err}");
            return ExitCode::FAILURE;
        }
    };

    println!("volume label : {}", image.label);
    println!("directories  : {}", image.dirs.len());
    println!("files        : {}", image.files.len());
    let mut total = 0u64;
    for (name, file) in &image.files {
        total += file.size;
        if prefix.is_empty() || name.starts_with(&prefix) {
            println!(
                "{name:60} {:>14} {} extent(s)",
                file.size,
                file.extents.len()
            );
        }
    }
    println!("total bytes  : {total}");
    ExitCode::SUCCESS
}
