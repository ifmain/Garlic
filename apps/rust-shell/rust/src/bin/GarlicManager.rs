#![cfg_attr(windows, windows_subsystem = "windows")]

use garlic_demo::manager::{Session, State, serve};
use std::io::{self, Read, Write};

fn main() -> io::Result<()> {
    let (session, listener) = Session::bind()?;
    println!("{} {}", session.address, session.token);
    io::stdout().flush()?;
    std::thread::spawn(|| {
        let _ = io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    #[cfg(windows)]
    let state = State::desktop()?;
    #[cfg(not(windows))]
    let state = State::new(false);
    serve(listener, session, state)
}
