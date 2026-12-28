#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    std::process::exit(dailybrief::cli::main());
}
