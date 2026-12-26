//! Embedded background recorder executable (`UplookRecorder.app/Contents/MacOS/uplook-recorder`)
//! registered via `SMAppService.agent` in the Mac App Store build.

use std::process::ExitCode;

fn main() -> ExitCode {
    match uplook_recorder::run() {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}
