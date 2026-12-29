use slint_build::{CompilerConfiguration, DefaultTranslationContext};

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
}
