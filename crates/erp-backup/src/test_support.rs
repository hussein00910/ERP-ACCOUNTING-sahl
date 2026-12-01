//! Helpers shared by the unit tests (unix only).

use std::path::Path;
use std::time::Duration;

/// Installs an executable `/bin/sh` script at `path`. The script answers
/// `--probe` with exit 0 before running `body`; that is used here to wait out
/// `ETXTBSY`: another test thread may have forked while the script was open for
/// writing, and executing it fails until that child has exec'd.
pub(crate) fn install_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!("#!/bin/sh\nif [ \"$1\" = \"--probe\" ]; then exit 0; fi\n{body}\n");
    {
        let f = std::fs::File::create(path).unwrap();
        std::io::Write::write_all(&mut &f, script.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..200 {
        match std::process::Command::new(path).arg("--probe").status() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => {
                other.unwrap();
                break;
            }
        }
    }
}
