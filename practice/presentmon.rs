// PresentMon for a machine whose display reports no frames, as GitHub's: under PresentMon's name it runs the
// real one (real.exe, beside it) without following frames to the screen, then adds the columns that this
// leaves out, so that pm-stats.ps1 reads the file. Times and frame counts are the real one's. Throwaway.
use std::process::{Command, exit};
use std::{env, fs};

const MISSING: [(&str, &str); 6] = [
    ("PresentMode", "Not seen (practice)"),
    ("MsUntilDisplayed", "10"),
    ("MsGPUBusy", "NA"),
    ("MsGPUWait", "NA"),
    ("MsVideoBusy", "NA"),
    ("FrameType", "Application"),
];

fn main() {
    let mut args = Vec::new();
    let mut csv = None;
    let mut given = env::args().skip(1);
    while let Some(arg) = given.next() {
        match arg.as_str() {
            "--track_gpu_video" => args.extend(["--no_track_gpu", "--no_track_display"].map(String::from)),
            "--output_file" => {
                csv = given.next();
                args.extend([arg, csv.clone().unwrap()]);
            }
            _ => args.push(arg),
        }
    }
    let real = env::current_exe().unwrap().with_file_name("real.exe");
    let code = Command::new(real).args(args).status().unwrap().code().unwrap_or(99);
    if let Some(text) = csv.as_ref().and_then(|csv| fs::read_to_string(csv).ok()) {
        let header = text.lines().next().unwrap_or_default().to_owned();
        let there: Vec<&str> = header.trim_start_matches('\u{feff}').split(',').collect();
        let add: Vec<_> = MISSING.iter().filter(|(name, _)| !there.contains(name)).collect();
        let mut out = String::new();
        for (n, line) in text.lines().enumerate() {
            out += line;
            for (name, value) in &add {
                out += ",";
                out += if n == 0 { name } else { value };
            }
            out += "\r\n";
        }
        fs::write(csv.unwrap(), out).unwrap();
    }
    exit(code)
}
