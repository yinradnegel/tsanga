pub fn validate_json_against_schema(val: &serde_json::Value, schema: &serde_json::Value) -> Vec<String> {
    let mut errs = Vec::new();
    check_schema_node("$", val, schema, &mut errs);
    errs
}

fn check_schema_node(path: &str, val: &serde_json::Value, schema: &serde_json::Value, errs: &mut Vec<String>) {
    if let Some(expected_ty) = schema.get("type").and_then(|v| v.as_str()) {
        let ok = match expected_ty {
            "object" => val.is_object(),
            "array" => val.is_array(),
            "string" => val.is_string(),
            "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
            "number" => val.is_number(),
            "boolean" => val.is_boolean(),
            "null" => val.is_null(),
            _ => true,
        };
        if !ok {
            errs.push(format!("{path}: expected type '{expected_ty}'"));
            return;
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(|v| v.as_array()) {
        if !allowed.iter().any(|a| a == val) {
            errs.push(format!("{path}: value not in schema enum"));
        }
    }
    if let (Some(obj), Some(req)) = (val.as_object(), schema.get("required").and_then(|v| v.as_array())) {
        for r in req {
            if let Some(k) = r.as_str() {
                if !obj.contains_key(k) {
                    errs.push(format!("{path}: missing required field '{k}'"));
                }
            }
        }
    }
    if let (Some(obj), Some(props)) = (val.as_object(), schema.get("properties").and_then(|v| v.as_object())) {
        for (k, sub_val) in obj {
            if let Some(sub_schema) = props.get(k) {
                check_schema_node(&format!("{path}.{k}"), sub_val, sub_schema, errs);
            }
        }
    }
    if schema.get("additionalProperties").and_then(|v| v.as_bool()) == Some(false) {
        if let (Some(obj), Some(props)) = (val.as_object(), schema.get("properties").and_then(|v| v.as_object())) {
            for k in obj.keys() {
                if !props.contains_key(k) {
                    errs.push(format!("{path}: unexpected additional property '{k}'"));
                }
            }
        }
    }
    if let Some(num) = val.as_f64() {
        if let Some(min_v) = schema.get("minimum").and_then(|v| v.as_f64()) {
            if num < min_v {
                errs.push(format!("{path}: value {num} < minimum {min_v}"));
            }
        }
        if let Some(max_v) = schema.get("maximum").and_then(|v| v.as_f64()) {
            if num > max_v {
                errs.push(format!("{path}: value {num} > maximum {max_v}"));
            }
        }
        if let Some(ex_min) = schema.get("exclusiveMinimum").and_then(|v| v.as_f64()) {
            if num <= ex_min {
                errs.push(format!("{path}: value {num} <= exclusiveMinimum {ex_min}"));
            }
        }
        if let Some(ex_max) = schema.get("exclusiveMaximum").and_then(|v| v.as_f64()) {
            if num >= ex_max {
                errs.push(format!("{path}: value {num} >= exclusiveMaximum {ex_max}"));
            }
        }
    }
    if let Some(s) = val.as_str() {
        let len = s.chars().count();
        if let Some(min_l) = schema.get("minLength").and_then(|v| v.as_u64()) {
            if (len as u64) < min_l {
                errs.push(format!("{path}: string len {len} < minLength {min_l}"));
            }
        }
        if let Some(max_l) = schema.get("maxLength").and_then(|v| v.as_u64()) {
            if (len as u64) > max_l {
                errs.push(format!("{path}: string len {len} > maxLength {max_l}"));
            }
        }
    }
    if let (Some(arr), Some(item_schema)) = (val.as_array(), schema.get("items")) {
        for (i, item) in arr.iter().enumerate() {
            check_schema_node(&format!("{path}[{i}]"), item, item_schema, errs);
        }
    }
    if let Some(arr) = val.as_array() {
        if let Some(min_i) = schema.get("minItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) < min_i {
                errs.push(format!("{path}: array len {} < minItems {min_i}", arr.len()));
            }
        }
        if let Some(max_i) = schema.get("maxItems").and_then(|v| v.as_u64()) {
            if (arr.len() as u64) > max_i {
                errs.push(format!("{path}: array len {} > maxItems {max_i}", arr.len()));
            }
        }
    }
    if let Some(branches) = schema.get("anyOf").and_then(|v| v.as_array()) {
        let ok = branches.iter().any(|sub| {
            let mut sub_errs = Vec::new();
            check_schema_node(path, val, sub, &mut sub_errs);
            sub_errs.is_empty()
        });
        if !ok {
            errs.push(format!("{path}: value did not match anyOf branches"));
        }
    }
    if let Some(branches) = schema.get("oneOf").and_then(|v| v.as_array()) {
        let matches = branches
            .iter()
            .filter(|sub| {
                let mut sub_errs = Vec::new();
                check_schema_node(path, val, sub, &mut sub_errs);
                sub_errs.is_empty()
            })
            .count();
        if matches != 1 {
            errs.push(format!("{path}: expected exactly 1 oneOf match, got {matches}"));
        }
    }
}
