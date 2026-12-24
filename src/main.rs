mod app;
mod platform;
fn main() {
    std::process::exit(match app::parse().and_then(platform::run) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("build-cache: {e:#}");
            1
        }
    })
}
