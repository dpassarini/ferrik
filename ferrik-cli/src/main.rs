fn main() {
    if let Err(err) = ferrik_cli::run() {
        if err.is::<ferrik_cli::SilentExitError>() {
            std::process::exit(1);
        }
        let json_mode = std::env::args().any(|a| a == "--json");
        if json_mode {
            let payload = serde_json::json!({
                "status": "error",
                "message": err.to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        } else {
            eprintln!("Error: {:#}", err);
        }
        std::process::exit(1);
    }
}
