mod benchmark;
mod capture;
mod client;
mod fake;
mod measure;
mod proc;
mod rng;
mod selftest;
mod shell;
mod stats;
mod util;

fn top_usage() -> &'static str {
    "usage: bestowen-bench <subcommand> [options]\n  benchmark   time LSP servers over one corpus at identical probe positions\n  capture     record the differential oracle from expert and bestowen\n  selftest    run the fake-server selftest\nRun a subcommand with --help for its options. With no subcommand, benchmark options are accepted directly."
}

fn run(args: Vec<String>) -> Result<i32, String> {
    if args.is_empty() {
        return benchmark::benchmark_main(&[]);
    }
    let first = args[0].as_str();
    let rest = &args[1..];
    match first {
        "benchmark" => benchmark::benchmark_main(rest),
        "capture" => capture::capture_main(rest),
        "selftest" => {
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                println!("usage: bestowen-bench selftest");
                return Ok(0);
            }
            if !rest.is_empty() {
                return Err(format!("unexpected argument {}", rest[0]));
            }
            selftest::selftest_main()
        }
        "fake-lsp" | "--stdio" => Ok(fake::fake_main(&args)),
        "--version" => {
            println!("bestowen-bench 0.1.0");
            Ok(0)
        }
        "-h" | "--help" => {
            println!("{}", top_usage());
            Ok(0)
        }
        _ if first.starts_with("--") => benchmark::benchmark_main(&args),
        _ => Err(format!("unknown subcommand '{first}'\n{}", top_usage())),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
