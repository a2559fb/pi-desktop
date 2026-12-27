fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_edition((1, 19))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        .with_bundled_translations("translations")
        .with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Failed to compile Slint UI");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icons/app/pi-coding-agent-desktop.ico")
            .set("ProductName", "Pi Coding Agent Desktop")
            .set(
                "FileDescription",
                "Native desktop frontend for the Pi coding agent",
            )
            .compile()
            .expect("Failed to embed Windows icon resource");
    }
}
