//! The `okilum-cored` executable of a source build: the library's commands plus
//! `brain`. Installed packages offer the library as `okilum cored …` (#4282).

const PROGRAM: okilum_cored::Program = okilum_cored::Program {
    name: "okilum-cored",
    more_help: "
    okilum-cored --vault <PATH> [--index-dir <PATH>]
    okilum-cored brain --brain-id <ID> --vault <PATH> --operational-dir <PATH>
                       --records-dir <PATH> --listen <ADDR> [--managed-brain]
                       [--config <PATH>] [--connector-config <PATH>]

    With no subcommand, serves the JSON-lines protocol on stdin/stdout.
    `brain` (Unix only) serves the separate ai-brain/v1 JSON-lines service on a loopback
            TCP address (docs/ai-brain-service.md). It is not part of the
            read-only reader protocol and takes its own options.
",
};

fn main() -> anyhow::Result<()> {
    PROGRAM.select();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "brain") {
        #[cfg(unix)]
        return okilum_brain::service::run_cli(&args[1..]);
        #[cfg(not(unix))]
        anyhow::bail!("The AI Brain source-store runtime is only available on Unix");
    }
    std::process::exit(okilum_cored::run(&args));
}
