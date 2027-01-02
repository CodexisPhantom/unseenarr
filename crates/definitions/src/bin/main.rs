//! `definition-support`: check definitions, compare a support baseline and
//! run definition fixtures (issue #715).

use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use definitions::{
    MAX_ARCHIVE_BYTES, SupportBaseline, SupportReport, check_fixtures, support_report_archive,
    support_report_folder, write_expected,
};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        return Err(usage());
    };
    match command {
        "report" => report(&args[1..]),
        "baseline" => baseline(&args[1..]),
        "check" => check(&args[1..]),
        "fixtures" => fixtures(&args[1..]),
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage:\n  definition-support report <definition-folder-or-archive> [--json]\n  definition-support baseline <definition-folder-or-archive> <file> [--commit <sha>] [--archive-sha256 <hash>]\n  definition-support check <definition-folder-or-archive> <baseline-file>\n  definition-support fixtures <fixture-dir> [--write-expected]".to_owned()
}

fn load_report(path: &str) -> Result<SupportReport, String> {
    let path = Path::new(path);
    if path.is_file() {
        let handle = std::fs::File::open(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let mut limited = handle.take(MAX_ARCHIVE_BYTES + 1);
        let mut bytes = Vec::new();
        limited
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        support_report_archive(&bytes)
    } else {
        support_report_folder(path)
    }
}

fn report(args: &[String]) -> Result<ExitCode, String> {
    let mut path: Option<&str> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if other.starts_with("--") => {
                return Err(format!("unknown option `{other}`\n{}", usage()));
            }
            other => {
                if path.replace(other).is_some() {
                    return Err(usage());
                }
            }
        }
    }
    let path = path.ok_or_else(usage)?;
    let report = load_report(path)?;
    if json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("cannot serialize report: {error}"))?;
        println!("{text}");
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_report(report: &SupportReport) {
    println!(
        "definitions: {}, supported: {}, unsupported: {}",
        report.summary.total, report.summary.supported, report.summary.unsupported
    );
    if !report.summary.by_feature.is_empty() {
        println!("unsupported features:");
        for (code, count) in &report.summary.by_feature {
            println!("  {code}: {count}");
        }
    }
    for entry in &report.definitions {
        if entry.supported {
            println!("  supported {}", entry.id);
        } else {
            let features: Vec<String> = entry
                .unsupported
                .iter()
                .map(|feature| format!("{} @ {} ({})", feature.code, feature.path, feature.reason))
                .collect();
            println!(
                "  unsupported {} ({}): {}",
                entry.id,
                entry.file,
                features.join("; ")
            );
        }
    }
}

fn baseline(args: &[String]) -> Result<ExitCode, String> {
    let mut positional = Vec::new();
    let mut commit = String::new();
    let mut archive_sha256 = String::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--commit" => {
                index += 1;
                commit = args.get(index).cloned().ok_or_else(usage)?;
            }
            "--archive-sha256" => {
                index += 1;
                archive_sha256 = args.get(index).cloned().ok_or_else(usage)?;
            }
            value if value.starts_with("--") => {
                return Err(format!("unknown option `{value}`\n{}", usage()));
            }
            value => positional.push(value.to_owned()),
        }
        index += 1;
    }
    let [path, file] = positional.as_slice() else {
        return Err(usage());
    };
    let report = load_report(path)?;
    let baseline = SupportBaseline::from_report(&report, commit, archive_sha256);
    let mut text = serde_json::to_string_pretty(&baseline)
        .map_err(|error| format!("cannot serialize baseline: {error}"))?;
    text.push('\n');
    std::fs::write(file, text).map_err(|error| format!("cannot write {file}: {error}"))?;
    Ok(ExitCode::SUCCESS)
}

fn check(args: &[String]) -> Result<ExitCode, String> {
    let [path, file] = args else {
        return Err(usage());
    };
    let baseline_text =
        std::fs::read_to_string(file).map_err(|error| format!("cannot read {file}: {error}"))?;
    let baseline: SupportBaseline = serde_json::from_str(&baseline_text)
        .map_err(|error| format!("invalid baseline {file}: {error}"))?;
    let report = load_report(path)?;
    let regressions = baseline.regressions(&report);
    if regressions.is_empty() {
        println!(
            "definition support matches the baseline ({} definitions, {} supported)",
            report.summary.total, report.summary.supported
        );
        Ok(ExitCode::SUCCESS)
    } else {
        for regression in &regressions {
            eprintln!("{}: {}", regression.id, regression.features.join(", "));
        }
        eprintln!(
            "{} definition(s) lost support or disappeared from the set",
            regressions.len()
        );
        Ok(ExitCode::FAILURE)
    }
}

fn fixtures(args: &[String]) -> Result<ExitCode, String> {
    let mut path: Option<&str> = None;
    let mut write = false;
    for arg in args {
        match arg.as_str() {
            "--write-expected" => write = true,
            other if other.starts_with("--") => {
                return Err(format!("unknown option `{other}`\n{}", usage()));
            }
            other => {
                if path.replace(other).is_some() {
                    return Err(usage());
                }
            }
        }
    }
    let path = Path::new(path.ok_or_else(usage)?);
    if write {
        let updated = write_expected(path)?;
        println!("updated {updated} fixture(s)");
        return Ok(ExitCode::SUCCESS);
    }
    match check_fixtures(path) {
        Ok(checked) => {
            println!("{checked} fixture(s) passed");
            Ok(ExitCode::SUCCESS)
        }
        Err(error) => {
            eprintln!("{error}");
            Ok(ExitCode::FAILURE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_report_refuses_an_oversized_archive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("indexers.zip");
        std::fs::write(&path, vec![0_u8; MAX_ARCHIVE_BYTES as usize + 1]).unwrap();
        let error = load_report(path.to_str().unwrap()).unwrap_err();
        assert!(error.contains("exceeds"), "{error}");
    }
}
