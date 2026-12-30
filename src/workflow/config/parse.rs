use std::{fmt, path::Path};

use anyhow::Result;
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

pub(super) fn decode(path: &Path, source: &str, draft: bool) -> Result<Value> {
    // JSON files must use JSON syntax. YAML also covers extensionless definitions.
    let node: Node = if path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
    {
        serde_json::from_str(source)?
    } else {
        let mut options = serde_saphyr::Options::default();
        options.merge_keys = serde_saphyr::MergeKeyPolicy::Error;
        // An ignored !include tag would otherwise turn a file name into literal text.
        options.reject_unsupported_tags = draft;
        serde_saphyr::from_str_with_options(source, options)?
    };
    Ok(node.0)
}

// Value's default deserializer silently overwrites duplicate JSON keys. Check each
// mapping before insertion, including nested objects inside arrays. Asking the YAML
// decoder for a Node key also prevents coercing numeric/boolean keys into role IDs.
struct Node(Value);

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a workflow value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut object = Map::new();
        while let Some(Node(key)) = map.next_key()? {
            let Value::String(key) = key else {
                return Err(A::Error::custom("expected a string mapping key"));
            };
            if object.contains_key(&key) {
                return Err(A::Error::custom(format!("duplicate mapping key {key:?}")));
            }
            object.insert(key, map.next_value::<Node>()?.0);
        }
        Ok(Node(Value::Object(object)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(Node(value)) = seq.next_element()? {
            items.push(value);
        }
        Ok(Node(Value::Array(items)))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Node, E> {
        Ok(Node(value.into()))
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Node, E> {
        Ok(Node(value.into()))
    }

    fn visit_unit<E: Error>(self) -> Result<Node, E> {
        Ok(Node(Value::Null))
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Node, E> {
        Ok(Node(value.into()))
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Node, E> {
        Ok(Node(value.into()))
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Node, E> {
        Ok(Node(value.into()))
    }
}
