#[cfg(target_os = "linux")]
mod linux;

#[cfg(not(target_os = "linux"))]
compile_error!(
    "The build-cache executable requires Linux. Build the portable core with cargo build --lib."
);

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(match linux::run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("build-cache: {e:#}");
            1
        }
    })
}
