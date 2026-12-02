#[path = "../../cli/src/main.rs"]
mod cli;

fn main() -> anyhow::Result<()> {
    cli::main()
}
