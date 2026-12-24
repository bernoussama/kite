//! Render an overlay scene offscreen:
//! `kite-overlay-snap --scene hud-bar --snap out.png --tree out.json [--scale 2]`

#![forbid(unsafe_code)]

use kite_overlay::scenes::{SCENES, render};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [flag] if flag == "--list-scenes" => {
            println!("{}", SCENES.join("\n"));
            Ok(())
        }
        [flag, scene, rest @ ..] if flag == "--scene" => render(scene, rest),
        _ => Err("usage: --list-scenes | --scene NAME [--snap OUT.png] [--tree OUT.json] [--scale N] [--at SECONDS]".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kite-overlay-snap: {error}");
            ExitCode::FAILURE
        }
    }
}
