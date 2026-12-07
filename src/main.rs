#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod args;
mod cache;
mod cli;
mod complete;
mod config;
mod events;
mod exec;
mod files;
mod gocache;
mod init;
mod job;
mod label;
mod plan;
mod query;
mod relpath;
mod rules;
mod sccache;
mod serve;
mod signals;
mod ui;
mod watch;
mod workspace;

fn main() {
    match cli::main() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            let style = ui::Style::detect();
            eprintln!("{} {e:#}", style.red("error:"));
            std::process::exit(2);
        }
    }
}
