use std::path::Path;

fn main() {
    if let Err(error) = run() {
        eprintln!("Release preparation failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["keygen", private, public] => {
            pipit_updater::release::generate_key(Path::new(private), Path::new(public))?
        }
        ["manifest", version, assets, notes, repository] => {
            let key = std::env::var("PIPIT_UPDATE_SIGNING_KEY")?;
            let notes = std::fs::read_to_string(notes)?;
            pipit_updater::release::create_manifest(
                &key,
                version,
                Path::new(assets),
                &notes,
                repository,
            )?;
        }
        _ => {
            return Err(
                "Use keygen PRIVATE PUBLIC or manifest VERSION ASSETS NOTES OWNER/REPO".into(),
            );
        }
    }
    Ok(())
}
