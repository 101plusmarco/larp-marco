//! Verifies that the three sun-shadow tile list replacements (`eae3498e6553afa8`,
//! `b8f3f7979d6bbc50`, `191ecaed66eea3b1`) agree on tile classification and bind
//! the R32_UINT tile list as `RWBuffer<uint>` without float bitcast conversions.

const COUNT: &str = include_str!("../../../shaders/replace/eae3498e6553afa8.compute.hlsl");
const WRITE: &str = include_str!("../../../shaders/replace/b8f3f7979d6bbc50.compute.hlsl");
const CLASSIFY: &str = include_str!("../../../shaders/replace/191ecaed66eea3b1.compute.hlsl");

fn code(source: &str) -> Vec<&str> {
    source
        .lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .collect()
}

fn classes(source: &str) -> Vec<&str> {
    let lines = code(source);
    let start = lines
        .iter()
        .position(|l| l.starts_with("uint mask = 0u;"))
        .expect("the class selection");
    let mut depth = 0i32;
    let mut end = start;
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        depth += l.matches('{').count() as i32 - l.matches('}').count() as i32;
        if depth == 0 && *l == "}" {
            end = i;
            break;
        }
    }
    assert!(end > start, "the class selection does not close");
    lines[start..=end].to_vec()
}

fn line<'a>(lines: &[&'a str], start: &str) -> &'a str {
    let found: Vec<&str> = lines.iter().copied().filter(|l| l.starts_with(start)).collect();
    assert_eq!(found.len(), 1, "one line starting with {start:?}: {found:?}");
    found[0]
}

#[test]
fn the_count_and_the_writer_classify_alike_and_use_uint_tile_words() {
    assert_eq!(classes(COUNT), classes(WRITE));
    let count_code = code(COUNT).join("\n");
    assert!(!count_code.contains("WaveGetLaneCount"));
    assert!(!count_code.contains("WaveGetLaneIndex"));
    assert!(!count_code.contains("WaveSize"));
    for (name, src) in [("count", COUNT), ("writer", WRITE)] {
        let lines = code(src);
        assert_eq!(
            line(&lines, "RWBuffer<"),
            "RWBuffer<uint> words = ResourceDescriptorHeap[min(list_word(table0, 1920u), NULL_SLOT)];",
            "{name} view"
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("asuint("), "{name} uses asuint");
        assert!(!joined.contains("float4"), "{name} uses float4");
    }
    assert_eq!(
        line(&code(WRITE), "words[min(at, MAX_ELEMENT)]"),
        "words[min(at, MAX_ELEMENT)] = value;"
    );
}

#[test]
fn the_classifier_reads_and_marks_the_tile_list_as_unsigned_words() {
    let lines = code(CLASSIFY);
    assert_eq!(
        line(&lines, "RWBuffer<"),
        "RWBuffer<uint> heap_rwbuffer(uint i) { RWBuffer<uint> r = ResourceDescriptorHeap[i]; return r; }"
    );
    assert_eq!(
        line(&lines, "uint typed_rw_x("),
        "uint typed_rw_x(uint e, uint i) { return heap_rwbuffer(min(e, NULL_SLOT))[min(i, MAX_INDEX)]; }"
    );
    assert_eq!(
        line(&lines, "void typed_rw_store("),
        "void typed_rw_store(uint e, uint i, uint w) { heap_rwbuffer(min(e, NULL_SLOT))[min(i, MAX_INDEX)] = w; }"
    );
    let all = lines.join("\n");
    assert!(!all.contains("RWBuffer<float4>"));
    assert!(!all.contains("asfloat(uint4(w,"));
}
