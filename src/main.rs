fn main() {
    match fnd::cli::main() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("fnd: {e:#}");
            std::process::exit(2);
        }
    }
}
