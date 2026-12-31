fn main() -> std::io::Result<()> {
    #[cfg(feature = "svg-surfaces")]
    {
        use std::{fs, io::Write, path::PathBuf};
        let out = PathBuf::from(
            std::env::var_os("OUT_DIR").ok_or_else(|| std::io::Error::other("missing OUT_DIR"))?,
        );
        for weight in ["Regular", "Bold"] {
            let font = format!("assets/fonts/AdwaitaSans-{weight}.ttf");
            println!("cargo:rerun-if-changed={font}");
            let file = fs::File::create(out.join(format!("{weight}.zlib")))?;
            let mut encoder = flate2::write::ZlibEncoder::new(file, flate2::Compression::best());
            encoder.write_all(&fs::read(font)?)?;
            encoder.finish()?;
        }
    }
    #[cfg(target_os = "windows")]
    windows_build();
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_build() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=../../packaging/windows/sprite.rc");
    println!("cargo:rerun-if-changed=../../packaging/windows/sprite.ico");
    if let Err(error) = embed_resource::compile_for(
        "../../packaging/windows/sprite.rc",
        ["sprite"],
        embed_resource::NONE,
    )
    .manifest_required()
    {
        println!("cargo::error={error}");
        std::process::exit(1);
    }
}
