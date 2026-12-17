use anyhow::Result;

fn main() -> Result<()> {
    #[cfg(target_os = "macos")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "context")
    {
        // SAFETY: single-threaded startup before SQLite and Tokio initialization.
        unsafe { remem::db::context_pages::install() };
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(remem::hook_cli::run())
}
