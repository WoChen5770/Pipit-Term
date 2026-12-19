fn main() {
    std::process::exit(pipit_mcp::run_cli(std::env::args_os().skip(1)));
}
