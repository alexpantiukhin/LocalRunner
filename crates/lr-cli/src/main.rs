use clap::{CommandFactory, FromArgMatches};
use lr_cli::commands::{run, version_text, Cli};

const STACK_BYTES: usize = 32 * 1024 * 1024;

fn main() {
    let code = std::thread::Builder::new()
        .name("localrunner".into())
        .stack_size(STACK_BYTES)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_BYTES)
                .build()
                .expect("the async runtime starts")
                .block_on(start())
        })
        .expect("the main thread starts")
        .join()
        .unwrap_or(101);
    std::process::exit(lr_cli::commands::slow::output_code(code));
}

async fn start() -> i32 {
    let version: &'static str = Box::leak(version_text().into_boxed_str());
    let args: Vec<String> = std::env::args().collect();
    let matches = match Cli::command().version(version).try_get_matches_from(&args) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == clap::error::ErrorKind::UnknownArgument {
                if let Some(hint) = lr_cli::commands::args::label_flag_hint(&args) {
                    eprintln!("error: unexpected argument '--label' found\n\n  {hint}");
                    std::process::exit(2);
                }
                if let Some(report) = lr_cli::commands::args::unknown_flag_report(
                    Cli::command(),
                    &args,
                    &e,
                    env!("CARGO_PKG_VERSION"),
                ) {
                    eprintln!("{report}");
                    std::process::exit(2);
                }
            }
            if e.use_stderr() {
                e.exit()
            }
            let printed = e.print();
            return match printed {
                Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                    eprintln!("error: cannot write the output: {e}");
                    1
                }
                _ => 0,
            };
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    run(cli).await
}
