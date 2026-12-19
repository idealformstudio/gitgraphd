use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::git;

/// The pager ggd picks itself, if any: `GGD_PAGER` when set, otherwise delta
/// when it is installed and git has no pager of its own configured. `None`
/// leaves the choice to git.
pub fn own_pager() -> Option<String> {
    if let Ok(pager) = std::env::var("GGD_PAGER")
        && !pager.is_empty()
    {
        return Some(pager);
    }
    if !git::has_pager_config() && git::delta_on_path() {
        return Some("delta".to_string());
    }
    None
}

/// Page already-coloured text through the pager the user configured (ggd's
/// own choice, else git's): for a pager ggd's viewer does not stand in for.
/// Returns when the pager exits.
pub fn page(text: &[u8]) -> Result<()> {
    let pager = match own_pager() {
        Some(p) => p,
        None => {
            let out = Command::new("git").args(["var", "GIT_PAGER"]).output();
            match out {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                _ => "less".to_string(),
            }
        }
    };
    if pager == "cat" {
        std::io::stdout().write_all(text)?;
        return Ok(());
    }
    let less = std::env::var("LESS").unwrap_or_default();
    let mouse = if less_supports_mouse() { " --mouse" } else { "" };
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&pager)
        .env("LESS", format!("{less} -R{mouse}").trim().to_string())
        // the same `-c delta.paging=always` git would export to delta
        .env("GIT_CONFIG_PARAMETERS", "'delta.paging=always'")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("could not run pager '{pager}'"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // quitting the pager early closes the pipe; that is not an error
        let _ = stdin.write_all(text);
    }
    let status = child.wait().context("pager")?;
    if !status.success() {
        bail!("pager exited with {status}");
    }
    Ok(())
}

/// `--mouse` arrived in less 530; the less that ships with macOS is older
/// and would refuse to start with it. Checked once per process.
pub fn less_supports_mouse() -> bool {
    use std::sync::OnceLock;
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let Ok(out) = Command::new("less").arg("--version").output() else {
            return false;
        };
        // first line: "less 668 (GNU regular expressions)"
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|v| v >= 530)
    })
}
