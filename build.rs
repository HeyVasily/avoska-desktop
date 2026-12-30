use slint_build::{CompilerConfiguration, DefaultTranslationContext};

#[path = "build/windows_resource.rs"]
mod windows_resource;

fn main() {
    // A `.slint` file is compiled without looking for a project file, so the edition goes here.
    let mut config = CompilerConfiguration::new()
        .with_edition((1, 19))
        // The default, set so that the environment cannot change the look.
        .with_style("fluent".into())
        .with_bundled_translations("translations")
        .with_default_translation_context(DefaultTranslationContext::None);
    if std::env::var("PROFILE").is_ok_and(|profile| profile == "debug") {
        // The tests need it to find elements.
        config = config.with_debug_info(true);
    }
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the user interface");

    let is_target = |key: &str, value: &str| std::env::var(key).is_ok_and(|it| it == value);
    if is_target("CARGO_CFG_TARGET_OS", "windows") && is_target("CARGO_CFG_TARGET_ENV", "msvc") {
        add_windows_resource();
    }
}

fn add_windows_resource() {
    const ICON: &str = "ui/icons/app.png";
    println!("cargo:rerun-if-changed={ICON}");
    let version = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        let number = std::env::var(format!("CARGO_PKG_VERSION_{part}")).expect("set by cargo");
        number.parse().expect("a version number")
    });
    let icon = std::fs::read(ICON).expect("read the icon");
    let out = std::env::var_os("OUT_DIR").expect("set by cargo");
    let file = std::path::Path::new(&out).join("avoska.res");
    let resource = windows_resource::resource("Avoska", version, &icon);
    std::fs::write(&file, resource).expect("write the resource");
    println!("cargo:rustc-link-arg-bins={}", file.display());
}
