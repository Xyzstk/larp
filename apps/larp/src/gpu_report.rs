//! `larp gpu-report`: a hardware and capability report for support issues.
//!
//! Markdown goes to stdout by default, one JSON object with `--json`, and
//! `--out <file>` writes either to a file and prints the path. A partial
//! report (device creation or a feature query failed) is still written in
//! full, then the command exits non-zero with the failing stages named. The
//! report is for triage, not a gate.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};

pub fn run(json: bool, out: Option<PathBuf>) -> Result<()> {
    // `agility::choose` runs first in `main`; this reads the decision it
    // recorded and asks for the system runtime only for this report.
    let capabilities = larp_gpu::capabilities::Capabilities::collect(crate::agility::runtime());
    let text = if json {
        capabilities.to_json()
    } else {
        capabilities.to_markdown()
    };
    let failed: Vec<&str> = capabilities
        .failures
        .iter()
        .map(|failure| failure.stage.as_str())
        .collect();
    emit(&text, &failed, out)
}

/// Writes `text` first, then reports a partial probe as an error. Writing
/// and rendering problems return their own error; a probe failure never
/// suppresses the JSON or Markdown that says what was collected.
fn emit(text: &str, failed_stages: &[&str], out: Option<PathBuf>) -> Result<()> {
    match out {
        Some(path) => {
            std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
            println!("{}", path.display());
        }
        None => {
            let mut stdout = std::io::stdout();
            stdout
                .write_all(text.as_bytes())
                .context("writing gpu-report to stdout")?;
            stdout.flush().context("flushing gpu-report stdout")?;
        }
    }
    if failed_stages.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(
            "gpu-report is partial ({}); the report was written",
            failed_stages.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::emit;

    #[test]
    fn a_partial_report_is_written_before_the_error() {
        let path =
            std::env::temp_dir().join(format!("larp-gpu-report-partial-{}", std::process::id()));
        let text = "{\"partial\": true}\n";
        let error =
            emit(text, &["device creation"], Some(path.clone())).expect_err("partial is an error");
        assert!(error.to_string().contains("device creation"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_complete_report_writes_and_succeeds() {
        let path =
            std::env::temp_dir().join(format!("larp-gpu-report-complete-{}", std::process::id()));
        emit("{}\n", &[], Some(path.clone())).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}\n");
        std::fs::remove_file(path).unwrap();
    }
}
