//! `lens-lsp`: the ZedLens language server, spoken over stdio.

mod autolinks;
mod blame;
mod blocks;
mod diff;
mod format;
mod git;
mod history;
mod http;
mod integrations;
mod md;
mod remotes;
mod reports;
mod rpc;
mod server;
mod settings;

fn main() {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("lens-lsp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let code = server::Server::new().run();
    std::process::exit(code);
}
