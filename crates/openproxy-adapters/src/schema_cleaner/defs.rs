use serde_json::Value;

pub const MAX_RECURSION_DEPTH: usize = 10;

fn extract_defs_from_key(
    map: &serde_json::Map<String, Value>,
    key: &str,
    defs: &mut serde_json::Map<String, Value>,
) {
    if let Some(Value::Object(d)) = map.get(key) {
        for (k, v) in d {
            defs.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

/// [NEW #952] 递归收集所有层级的 $defs 和 definitions
///
/// MCP 工具的 schema 可能在任意嵌套层级定义 $defs，而非仅在根层级。
/// 此函数深度遍历整个 schema，收集所有定义到统一的 map 中。
pub fn collect_all_defs(value: &Value, defs: &mut serde_json::Map<String, Value>) {
    let mut stack = vec![(value, 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_RECURSION_DEPTH {
            continue;
        }
        match cur {
            Value::Object(map) => {
                extract_defs_from_key(map, "$defs", defs);
                extract_defs_from_key(map, "definitions", defs);
                for (key, v) in map {
                    if key != "$defs" && key != "definitions" {
                        stack.push((v, depth + 1));
                    }
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
}

fn fallback_unresolved_ref(map: &mut serde_json::Map<String, Value>, ref_path: &str) {
    map.insert("type".to_string(), serde_json::json!("string"));
    if !map.contains_key("description") {
        map.insert(
            "description".to_string(),
            Value::String(String::with_capacity(32 + ref_path.len())),
        );
    }
    if let Some(Value::String(s)) = map.get_mut("description")
        && !s.contains(ref_path)
    {
        if !s.is_empty() {
            s.push(' ');
        }
        use std::fmt::Write;
        let _ = write!(s, "(Unresolved $ref: {ref_path})");
    }
}

const MAX_REF_EXPANSIONS: usize = 512;

fn resolve_ref_path(
    map: &mut serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    ref_path: &str,
    depth: usize,
    visiting: &mut std::collections::HashSet<String>,
    remaining_budget: &mut usize,
) {
    let ref_name = ref_path.split('/').next_back().unwrap_or(ref_path);
    if *remaining_budget == 0 || !visiting.insert(ref_name.to_string()) {
        fallback_unresolved_ref(map, ref_path);
        return;
    }
    *remaining_budget -= 1;

    let Some(Value::Object(def_map)) = defs.get(ref_name) else {
        visiting.remove(ref_name);
        fallback_unresolved_ref(map, ref_path);
        return;
    };

    for (k, v) in def_map {
        if !map.contains_key(k) {
            map.insert(k.clone(), v.clone());
        }
    }
    flatten_refs_inner(map, defs, depth + 1, visiting, remaining_budget);
    visiting.remove(ref_name);
}

fn flatten_refs_in_children(
    map: &mut serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    depth: usize,
    visiting: &mut std::collections::HashSet<String>,
    remaining_budget: &mut usize,
) {
    for (_, v) in map.iter_mut() {
        match v {
            Value::Object(child_map) => {
                flatten_refs_inner(child_map, defs, depth + 1, visiting, remaining_budget);
            }
            Value::Array(arr) => {
                for item in arr {
                    if let Value::Object(item_map) = item {
                        flatten_refs_inner(item_map, defs, depth + 1, visiting, remaining_budget);
                    }
                }
            }
            _ => {}
        }
    }
}

fn flatten_refs_inner(
    map: &mut serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    depth: usize,
    visiting: &mut std::collections::HashSet<String>,
    remaining_budget: &mut usize,
) {
    if depth > MAX_RECURSION_DEPTH || *remaining_budget == 0 {
        tracing::warn!(
            "[Schema-Flatten] Max recursion depth or budget reached, stopping ref expansion."
        );
        return;
    }

    if let Some(Value::String(ref_path)) = map.remove("$ref") {
        resolve_ref_path(map, defs, &ref_path, depth, visiting, remaining_budget);
        return;
    }

    flatten_refs_in_children(map, defs, depth, visiting, remaining_budget);
}

/// 递归展开 $ref
pub fn flatten_refs(
    map: &mut serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    depth: usize,
) {
    let mut visiting = std::collections::HashSet::new();
    let mut remaining_budget = MAX_REF_EXPANSIONS;
    flatten_refs_inner(map, defs, depth, &mut visiting, &mut remaining_budget);
}
