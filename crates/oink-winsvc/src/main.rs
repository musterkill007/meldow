fn main() {
    #[cfg(windows)]
    if let Err(error) = oink_foundation::process::initialize_priority() {
        eprintln!("Meldow process priority initialization failed: {error}");
        std::process::exit(1);
    }
    #[cfg(windows)]
    if let Err(e) = oink_winsvc::run() {
        eprintln!("Meldow input service: {e}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    eprintln!("Meldow input service requires Windows");
}
