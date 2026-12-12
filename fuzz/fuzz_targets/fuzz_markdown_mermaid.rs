#![no_main]

use ftui_extras::markdown::{MarkdownRenderer, MarkdownTheme};
use ftui_extras::mermaid::{
    MermaidCompatibilityMatrix, MermaidConfig, MermaidFallbackPolicy, normalize_ast_to_ir,
    parse_with_diagnostics,
};
use ftui_extras::mermaid_layout::layout_diagram;
use ftui_render::budget::DegradationLevel;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    if input.len() > 2048 {
        return;
    }

    // 1. Fuzz MarkdownRenderer across degradation levels.
    let renderer = MarkdownRenderer::new(MarkdownTheme::default());
    let _ = renderer.render(input);
    let _ = renderer.render_with_degradation(input, DegradationLevel::SimpleBorders);
    let _ = renderer.render_with_degradation(input, DegradationLevel::EssentialOnly);
    let _ = renderer.render_with_degradation(input, DegradationLevel::Skeleton);

    // 2. Fuzz Mermaid parser -> IR normalization -> layout.
    let parsed = parse_with_diagnostics(input);
    let config = MermaidConfig::default();
    let matrix = MermaidCompatibilityMatrix::default();
    let policy = MermaidFallbackPolicy::default();
    let ir_parse = normalize_ast_to_ir(&parsed.ast, &config, &matrix, &policy);
    let _ = layout_diagram(&ir_parse.ir, &config);
});
