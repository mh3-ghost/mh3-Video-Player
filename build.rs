use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/mh3-video-player-icon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let icon = manifest_dir.join("assets/mh3-video-player-icon.ico");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("build output dir"));
    let resource_script = out_dir.join("mh3-video-player.rc");
    let resource_file = out_dir.join("mh3-video-player.res");
    let icon_path = icon
        .canonicalize()
        .expect("application icon is missing")
        .display()
        .to_string()
        .replace('\\', "\\\\");

    fs::write(&resource_script, format!("1 ICON \"{icon_path}\"\n"))
        .expect("write Windows resource script");

    let rc = find_resource_compiler().expect("Windows SDK resource compiler (rc.exe) not found");
    let output = Command::new(&rc)
        .arg("/nologo")
        .arg(format!("/fo{}", resource_file.display()))
        .arg(&resource_script)
        .output()
        .unwrap_or_else(|error| panic!("failed to run {}: {error}", rc.display()));
    if !output.status.success() {
        panic!(
            "Windows resource compilation failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    println!(
        "cargo:rustc-link-arg-bin=mh3-video-player={}",
        resource_file.display()
    );
}

fn find_resource_compiler() -> Option<PathBuf> {
    if let Some(rc) = env::var_os("RC") {
        let rc = PathBuf::from(rc);
        let candidate = if rc.is_dir() { rc.join("rc.exe") } else { rc };
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    for variable in ["WindowsSdkVerBinPath", "WindowsSdkDir"] {
        if let Some(root) = env::var_os(variable).map(PathBuf::from) {
            for candidate in [root.join("x64/rc.exe"), root.join("bin/x64/rc.exe")] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if let Some(candidate) = sdk_compiler_in(&root.join("bin")) {
                return Some(candidate);
            }
        }
    }

    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    sdk_compiler_in(kits)
}

fn sdk_compiler_in(directory: &Path) -> Option<PathBuf> {
    let mut versions = fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("x64/rc.exe").is_file())
        .collect::<Vec<_>>();
    versions.sort();
    versions.pop().map(|version| version.join("x64/rc.exe"))
}
