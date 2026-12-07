// 作った版のコミットを埋め込む。Jarvis が自身を改修するとき、いま動いている版を起点にするため（src/selfedit.rs）。
fn main() {
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=TERP_COMMIT={commit}");
    // HEAD が動いたときだけ作り直す
    println!("cargo:rerun-if-changed=../.git/HEAD");
    println!("cargo:rerun-if-changed=../.git/refs/heads");
}
