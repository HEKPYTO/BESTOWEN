use bestowen_harness::{conformance, fake, measure, protocol, soak, windows_check};

fn print_usage() {
    println!("usage: bestowen-lsp COMMAND [options]");
    println!("commands:");
    println!("  soak CORPUS [options] [--selftest]");
    println!("  conformance [CORPUS] [options] [--selftest]");
    println!("  protocol [--selftest]");
    println!("  windows-check [--binary PATH] [--timeout SECONDS]");
    println!("  measure CORPUS [options]");
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first() else {
        print_usage();
        return 2;
    };
    let rest: &[String] = &args[1..];
    match command.as_str() {
        "__fake-soak" => fake::soak_server(),
        "__fake-protocol" => fake::protocol_server(),
        "__fake-conformance" => fake::conformance_server(),
        "soak" => soak::main(rest),
        "conformance" => conformance::main(rest),
        "protocol" => protocol::main(rest),
        "windows-check" => windows_check::main(rest),
        "measure" => measure::main(rest),
        "--help" | "-h" | "help" => {
            print_usage();
            0
        }
        other => {
            eprintln!("bestowen-lsp: unknown command {}", other);
            print_usage();
            2
        }
    }
}
