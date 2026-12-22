//! Build script compiling native `.metal` shaders into `OUT_DIR/shaders.metallib` on macOS.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

const SHADERS: &[&str] = &["quad", "glyph", "sprite", "path", "grid"];

const XCRUN_PREFIXES: &[&[&str]] = &[
    &["-toolchain", "Metal"],
    &["--toolchain", "com.apple.dt.toolchain.Metal"],
    &["-toolchain", "Metal", "-sdk", "macosx"],
    &["-sdk", "macosx"],
    &[],
];

fn fail_toolchain(detail: &str) -> ! {
    eprintln!(
        "error: macOS Metal shader toolchain unavailable ({detail}). \
         Ensure Xcode is selected and `xcrun` can invoke `metal` and `metallib` \
         (try: `xcodebuild -downloadComponent MetalToolchain`)."
    );
    exit(1);
}

fn try_xcrun_prefix(tool: &str, verify_version: bool, prefix: &[&str]) -> Option<Vec<String>> {
    let mut find_cmd = Command::new("xcrun");
    find_cmd.args(prefix).args(["--find", tool]);
    let find_out = find_cmd.output().ok()?;
    if !find_out.status.success() {
        return None;
    }
    let resolved = String::from_utf8_lossy(&find_out.stdout);
    let line = resolved.lines().last().map(str::trim)?;
    if line.is_empty() || !Path::new(line).exists() {
        return None;
    }
    if verify_version {
        let mut ver_cmd = Command::new("xcrun");
        ver_cmd.args(prefix).args([tool, "--version"]);
        let ver_out = ver_cmd.output().ok()?;
        if !ver_out.status.success() {
            return None;
        }
    }
    Some(prefix.iter().map(|s| (*s).to_string()).collect())
}

fn discover_metal_toolchain_id() -> Option<String> {
    let output = Command::new("xcodebuild")
        .args(["-showComponent", "MetalToolchain"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("Toolchain Identifier:") {
            let id = rest.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn find_xcrun_tool(
    tool: &str,
    verify_version: bool,
    preferred_prefix: Option<&[String]>,
    dynamic_toolchain: Option<&str>,
) -> Option<Vec<String>> {
    if let Some(prefix) = preferred_prefix {
        let refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
        if let Some(found) = try_xcrun_prefix(tool, verify_version, &refs) {
            return Some(found);
        }
    }
    for &prefix in XCRUN_PREFIXES {
        if let Some(found) = try_xcrun_prefix(tool, verify_version, prefix) {
            return Some(found);
        }
    }
    if let Some(toolchain_id) = dynamic_toolchain {
        let prefix = ["--toolchain", toolchain_id];
        if let Some(found) = try_xcrun_prefix(tool, verify_version, &prefix) {
            return Some(found);
        }
    }
    None
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    println!("cargo:rerun-if-changed=src/gpu/metal/shaders");
    println!("cargo:rerun-if-changed=src/gpu/metal/shaders/common.metal");
    for shader in SHADERS {
        println!("cargo:rerun-if-changed=src/gpu/metal/shaders/{shader}.metal");
    }
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rerun-if-env-changed=TOOLCHAINS");

    let out_dir = match env::var_os("OUT_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => fail_toolchain("OUT_DIR environment variable is not set"),
    };

    let metal_prefix = match find_xcrun_tool("metal", true, None, None) {
        Some(prefix) => prefix,
        None => {
            let dynamic_id = discover_metal_toolchain_id();
            match find_xcrun_tool("metal", true, None, dynamic_id.as_deref()) {
                Some(prefix) => prefix,
                None => fail_toolchain("could not find a working `metal` compiler via `xcrun`"),
            }
        }
    };
    let metallib_prefix = match find_xcrun_tool("metallib", true, Some(&metal_prefix), None) {
        Some(prefix) => prefix,
        None => {
            let dynamic_id = discover_metal_toolchain_id();
            match find_xcrun_tool(
                "metallib",
                false,
                Some(&metal_prefix),
                dynamic_id.as_deref(),
            ) {
                Some(prefix) => prefix,
                None => fail_toolchain("could not find a working `metallib` linker via `xcrun`"),
            }
        }
    };

    let shader_dir = Path::new("src/gpu/metal/shaders");
    let mut air_paths: Vec<PathBuf> = Vec::with_capacity(SHADERS.len());

    let is_debug = env::var("PROFILE").as_deref() == Ok("debug");

    for shader in SHADERS {
        let src_path = shader_dir.join(format!("{shader}.metal"));
        let air_path = out_dir.join(format!("{shader}.air"));

        let mut cmd = Command::new("xcrun");
        cmd.args(&metal_prefix)
            .arg("metal")
            .arg("-I")
            .arg(shader_dir)
            .arg("-c");
        if is_debug {
            cmd.arg("-gline-tables-only").arg("-frecord-sources");
        }
        cmd.arg(&src_path).arg("-o").arg(&air_path);

        let output = match cmd.output() {
            Ok(out) => out,
            Err(err) => fail_toolchain(&format!("failed to invoke `xcrun metal`: {err}")),
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            eprintln!(
                "error: Metal shader compilation failed for {}:\n{stderr}\n{stdout}",
                src_path.display()
            );
            exit(1);
        }
        air_paths.push(air_path);
    }

    let metallib_path = out_dir.join("shaders.metallib");
    let mut link_cmd = Command::new("xcrun");
    link_cmd.args(&metallib_prefix).arg("metallib");
    for air in &air_paths {
        link_cmd.arg(air);
    }
    link_cmd.arg("-o").arg(&metallib_path);

    let link_output = match link_cmd.output() {
        Ok(out) => out,
        Err(err) => fail_toolchain(&format!("failed to invoke `xcrun metallib`: {err}")),
    };
    if !link_output.status.success() {
        let stderr = String::from_utf8_lossy(&link_output.stderr);
        let stdout = String::from_utf8_lossy(&link_output.stdout);
        eprintln!("error: Metal library linking failed:\n{stderr}\n{stdout}");
        exit(1);
    }

    let meta = match fs::metadata(&metallib_path) {
        Ok(m) => m,
        Err(err) => fail_toolchain(&format!(
            "compiled `{}` is missing: {err}",
            metallib_path.display()
        )),
    };
    if meta.len() <= 64 {
        fail_toolchain(&format!(
            "compiled `{}` is unexpectedly small ({} bytes)",
            metallib_path.display(),
            meta.len()
        ));
    }
}
