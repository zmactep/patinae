use std::env;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use patinae_scene::Session;
use patinae_session::{
    load_prs_document, prs::write_prs, PRS_FORMAT_VERSION, PRS_PRODUCER_VERSION,
};

const HELP: &str = "\
Upgrade legacy Patinae PRS sessions to the current format.

Usage:
  prs-upgrade <input.prs> <output.prs>

The output path must not exist. The input file is never modified.
Reads the same historical session formats as the Patinae viewer.
";

fn main() {
    if let Err(error) = run() {
        eprintln!("prs-upgrade: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Some((input, output)) = parse_arguments()? else {
        return Ok(());
    };

    let (source, objects) = upgrade_path(&input, &output)?;
    println!("Upgraded {} -> {}", input.display(), output.display());
    println!("Source: PRS format v{source}");
    println!("Objects: {objects}");
    println!("Output: PRS format v{PRS_FORMAT_VERSION}, Patinae {PRS_PRODUCER_VERSION}");
    Ok(())
}

fn parse_arguments() -> Result<Option<(PathBuf, PathBuf)>> {
    let mut arguments = env::args_os();
    let _program = arguments.next();
    let Some(first) = arguments.next() else {
        print!("{HELP}");
        return Ok(None);
    };

    if first == "--help" || first == "-h" {
        print!("{HELP}");
        return Ok(None);
    }
    if first == "--version" || first == "-V" {
        println!("prs-upgrade {PRS_PRODUCER_VERSION}");
        return Ok(None);
    }

    let output = arguments
        .next()
        .context("missing output path; run with --help for usage")?;
    ensure!(
        arguments.next().is_none(),
        "too many arguments; run with --help for usage"
    );
    Ok(Some((PathBuf::from(first), PathBuf::from(output))))
}

fn upgrade_path(input: &Path, output: &Path) -> Result<(u32, usize)> {
    ensure!(
        input
            .extension()
            .is_some_and(|extension| extension == "prs"),
        "input path must have a .prs extension: {}",
        input.display()
    );
    ensure!(
        output
            .extension()
            .is_some_and(|extension| extension == "prs"),
        "output path must have a .prs extension: {}",
        output.display()
    );

    let document =
        load_prs_document(input).with_context(|| format!("reading {}", input.display()))?;
    if document.prs_format_version == PRS_FORMAT_VERSION {
        bail!("{} already uses the current PRS format", input.display());
    }
    for message in document.warning_messages() {
        eprintln!("{message}");
    }
    write_verified_session(&document.session, output)?;
    Ok((document.prs_format_version, document.session.registry.len()))
}

fn write_verified_session(session: &Session, output: &Path) -> Result<()> {
    let claim = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| {
            format!(
                "output already exists or cannot be created: {}",
                output.display()
            )
        })?;

    let result = (|| -> Result<()> {
        write_prs(session, claim)
            .with_context(|| format!("failed to write upgraded PRS {}", output.display()))?;
        let document = load_prs_document(output)
            .with_context(|| format!("failed to verify upgraded PRS {}", output.display()))?;
        ensure!(
            document.prs_format_version == PRS_FORMAT_VERSION,
            "verification returned PRS format v{}, expected v{}",
            document.prs_format_version,
            PRS_FORMAT_VERSION
        );
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

#[test]
fn existing_output_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("output.prs");
    fs::write(&output, b"keep me").unwrap();

    let error = write_verified_session(&Session::new(), &output).unwrap_err();
    assert!(error.to_string().contains("output already exists"));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
}

#[test]
fn current_document_is_rejected_without_creating_output() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("current.prs");
    let output = dir.path().join("output.prs");
    patinae_session::save_prs(&Session::new(), &input).unwrap();

    let error = upgrade_path(&input, &output).unwrap_err();
    assert!(error
        .to_string()
        .contains("already uses the current PRS format"));
    assert!(!output.exists());
}
