//! `rrl`: check Robtic Rules plugins from the command line.
//!
//!   rrl check <file.rrl>...     errors and warnings (exit 1 if any error)
//!   rrl permissions <file.rrl>  what the plugin asks to do
//!   rrl test <file.rrl>...      run the plugin's tests (exit 1 if any fails)
//!   rrl ast <file.rrl>          the parsed tree as JSON

use std::process::ExitCode;

const USAGE: &str = "Usage:\n  rrl check <file.rrl>...\n  rrl permissions <file.rrl>\n  rrl test <file.rrl>...\n  rrl ast <file.rrl>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), files) = (args.first(), &args[1.min(args.len())..]) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if files.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let mut failed = false;
    for file in files {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{file}: can't read it ({e})");
                failed = true;
                continue;
            }
        };
        let (plugin, report) = rrl::check_source(&src);
        match cmd.as_str() {
            "check" => {
                for d in &report.diagnostics {
                    println!("{file}:{d}");
                }
                let (e, w) = (report.errors().count(), report.warnings().count());
                println!("{file}: {} error{}, {} warning{}", e, if e == 1 { "" } else { "s" }, w, if w == 1 { "" } else { "s" });
                failed |= e > 0;
            }
            "permissions" => {
                if !report.ok() {
                    for d in report.errors() {
                        println!("{file}:{d}");
                    }
                    failed = true;
                    continue;
                }
                let name = plugin.map(|p| p.name).unwrap_or_default();
                println!("{name} wants to:");
                for p in &report.permissions {
                    println!("  - {p}");
                }
            }
            "test" => {
                let (report, results) = rrl::test_source(&src);
                let Some(results) = results else {
                    for d in report.errors() {
                        println!("{file}:{d}");
                    }
                    failed = true;
                    continue;
                };
                let passed = results.iter().filter(|t| t.passed).count();
                for t in &results {
                    println!("{} {}", if t.passed { "  ok  " } else { "  FAIL" }, t.name);
                    for f in &t.failures {
                        println!("        {file}:{}:{}  {}", f.line, f.col, f.message);
                    }
                }
                println!("{file}: {passed} of {} tests passed", results.len());
                failed |= passed != results.len();
            }
            "ast" => match plugin {
                Some(p) => println!("{}", serde_json::to_string_pretty(&p).expect("the tree serialises")),
                None => {
                    for d in &report.diagnostics {
                        println!("{file}:{d}");
                    }
                    failed = true;
                }
            },
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
