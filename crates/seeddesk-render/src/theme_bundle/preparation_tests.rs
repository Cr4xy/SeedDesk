//! The answer a theme preparation child writes, read back under its caps.

use super::preparation::{
    encode_answer, read_answer, AnswerLimits, ContentAnswer, ContentRequest, MaterialBudget,
    MaterialSource, PreparedMaterial, PreparedPicture, MAX_PREPARED_SHADER_TEXT_BYTES,
};
use crate::pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL;
use crate::vector::AssetDecodeBudgets;
use crate::wgsl::{validate_and_compile_with_policy, ShaderPolicy};

/// A material compiled as a child answers it: without SPIR-V.
fn material() -> PreparedMaterial {
    let wgsl = format!(
        "{MATERIAL_PASS_PRELUDE_WGSL}
@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {{
    return load_input0(v.position.xy);
}}
"
    );
    let mut compiled =
        validate_and_compile_with_policy(&wgsl, &ShaderPolicy::theme_material()).unwrap();
    compiled.spirv = Vec::new();
    PreparedMaterial {
        compiled,
        uses_time: false,
        uses_pointer: false,
        reads_input0: true,
        reads_input1: false,
    }
}

fn request(materials: usize, planned: Vec<(u32, u32)>) -> ContentRequest {
    ContentRequest {
        budgets: AssetDecodeBudgets::default(),
        materials: vec![
            MaterialSource {
                wgsl: String::new(),
                budget: MaterialBudget::Standard,
            };
            materials
        ],
        emblems: vec![Vec::new(); planned.len()],
        planned,
        vulkan: None,
    }
}

fn answer(materials: Vec<PreparedMaterial>, pictures: Vec<PreparedPicture>) -> ContentAnswer {
    ContentAnswer {
        materials: materials.into_iter().map(Ok).collect(),
        pictures: pictures.into_iter().map(Ok).collect(),
    }
}

fn picture(width: u32, height: u32) -> PreparedPicture {
    PreparedPicture {
        width,
        height,
        rgba: vec![7; (width * height * 4) as usize],
    }
}

#[track_caller]
fn refusal(answer: &ContentAnswer, request: &ContentRequest) -> String {
    let bytes = encode_answer(answer).unwrap();
    format!(
        "{:#}",
        read_answer(&bytes, &AnswerLimits::new(request)).unwrap_err()
    )
}

#[test]
fn an_answer_within_its_caps_reads_back_as_written() {
    let mut written = answer(vec![material()], vec![picture(3, 2)]);
    written
        .materials
        .push(Err("the shader is not valid WGSL".to_owned()));
    let request = request(2, vec![(3, 2)]);
    let bytes = encode_answer(&written).unwrap();
    assert_eq!(
        read_answer(&bytes, &AnswerLimits::new(&request)).unwrap(),
        written
    );
}

#[test]
fn the_reader_refuses_an_answer_beyond_its_caps_or_its_request() {
    let mut long = material();
    long.compiled.normalized_wgsl = "a".repeat(MAX_PREPARED_SHADER_TEXT_BYTES as usize + 1);
    let found = refusal(&answer(vec![long], Vec::new()), &request(1, Vec::new()));
    assert!(found.contains("exceeds 1 MiB"), "{found}");

    // Sixteen texts of 1 MiB each and one more material: more than 16 MiB
    // together, though the whole answer stays within its length.
    let mut full = material();
    full.compiled.normalized_wgsl = "a".repeat(MAX_PREPARED_SHADER_TEXT_BYTES as usize);
    let mut materials = vec![full; 16];
    materials.push(material());
    let found = refusal(&answer(materials, Vec::new()), &request(17, Vec::new()));
    assert!(found.contains("exceed 16 MiB together"), "{found}");

    // An answer longer than all it may hold is refused unread.
    let limits = AnswerLimits::new(&request(1, Vec::new()));
    let oversized = vec![0; limits.max_answer_bytes() as usize + 1];
    let found = format!("{:#}", read_answer(&oversized, &limits).unwrap_err());
    assert!(found.contains("exceeds the"), "{found}");

    // SPIR-V, which the daemon never keeps for a repository material.
    let mut with_spirv = material();
    with_spirv.compiled.spirv = vec![0x0723_0203];
    let found = refusal(
        &answer(vec![with_spirv], Vec::new()),
        &request(1, Vec::new()),
    );
    assert!(found.contains("SPIR-V"), "{found}");

    let found = refusal(
        &answer(Vec::new(), vec![picture(3, 2)]),
        &request(0, vec![(2, 3)]),
    );
    assert!(found.contains("was planned"), "{found}");

    for asked in [request(2, Vec::new()), request(1, vec![(3, 2)])] {
        let found = refusal(&answer(vec![material()], Vec::new()), &asked);
        assert!(found.contains("were asked for"), "{found}");
    }

    let request = request(1, Vec::new());
    let bytes = encode_answer(&answer(vec![material()], Vec::new())).unwrap();
    let limits = AnswerLimits::new(&request);
    let cut = read_answer(&bytes[..bytes.len() - 1], &limits).unwrap_err();
    assert!(format!("{cut:#}").contains("ends early"), "{cut:#}");
    let mut garbled = bytes.clone();
    garbled[8] = b'!';
    assert!(read_answer(&garbled, &limits).is_err());
}
