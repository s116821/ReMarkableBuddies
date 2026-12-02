use anyhow::{ensure, Result};
use remarkable_open_sdk::native_adapter::ReaderFacts;
use serde_json::Value;

pub(super) fn order_matches(
    content: &Value,
    pages: &[Value],
    facts: &ReaderFacts,
    installed: bool,
) -> Result<bool> {
    // A plain list with no ordering or deletion fields retains its exact SDK-order check.
    if installed
        && content["fileType"] == "notebook"
        && pages
            .iter()
            .any(|page| page.get("idx").is_some() || page.get("deleted").is_some())
    {
        let page_id = facts.page().page.to_string();
        let mut seen_source = false;
        for entry in pages {
            if let Some(deleted) = entry.get("deleted") {
                ensure!(
                    deleted["value"].is_boolean(),
                    "unknown notebook page deletion state"
                );
            }
            if entry["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(&page_id))
            {
                ensure!(!seen_source, "duplicate selected notebook page");
                seen_source = true;
            }
        }
        let visible = crate::device::native_page::saved_page_order(content)?;
        return Ok(visible.len() == facts.order().len()
            && visible
                .iter()
                .zip(facts.order())
                .all(|((_, saved_id), id)| *saved_id == id.to_string()));
    }

    Ok(pages.len() == facts.order().len()
        && pages
            .iter()
            .zip(facts.order())
            .all(|(page, id)| page["id"] == id.to_string()))
}

pub(super) fn eligible(content: &Value, page: &Value, installed: bool) -> bool {
    let notebook = content["fileType"] == "notebook";
    let live = page.get("deleted").is_none()
        || (installed && notebook && page["deleted"]["value"] == false);
    live && (!notebook || (page["template"]["value"] == "Blank" && page.get("redir").is_none()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_notebook_source_uses_the_visible_page_order() {
        use remarkable_open_sdk::{PageKey, Uuid};
        use serde_json::json;

        let document = Uuid::parse("00000000-0000-0000-0000-000000000001").unwrap();
        let source = Uuid::parse("00000000-0000-0000-0000-0000000000a2").unwrap();
        let neighbor = Uuid::parse("00000000-0000-0000-0000-000000000003").unwrap();
        let removed = "00000000-0000-0000-0000-000000000004";
        let observed = |order| {
            ReaderFacts::new(
                PageKey {
                    document,
                    page: source,
                },
                order,
            )
            .unwrap()
        };
        let source_row = json!({
            "id": source.to_string(), "idx": {"value": "a"},
            "deleted": {"value": false}, "template": {"value": "Blank"}
        });
        let deleted_row = json!({"id": removed, "idx": {"value": "b"}, "deleted": {"value": true}});
        let neighbor_row = json!({"id": neighbor.to_string(), "idx": {"value": "c"}});
        let mut content = json!({
            "fileType": "notebook", "cPages": {"pages": [deleted_row, source_row]}
        });
        let matches_order = |content: &Value, facts: &ReaderFacts, installed| {
            let pages = content["cPages"]["pages"].as_array().unwrap();
            order_matches(content, pages, facts, installed)
        };
        let single = observed(vec![source]);
        assert!(matches_order(&content, &single, true).unwrap());
        assert!(eligible(&content, &source_row, true));
        assert!(!eligible(&content, &source_row, false));
        assert!(!eligible(&content, &deleted_row, true));

        let plain_source = json!({"id": source.to_string(), "template": {"value": "Blank"}});
        let plain = json!({"fileType": "notebook", "cPages": {"pages": [plain_source]}});
        assert!(matches_order(&plain, &single, true).unwrap());
        assert!(eligible(&plain, &plain_source, true));
        for unsuitable in [
            json!({"template": {"value": "Lined"}}),
            json!({"template": {"value": "Blank"}, "redir": {"value": 0}}),
        ] {
            assert!(!eligible(&plain, &unsuitable, true));
        }

        content["cPages"]["pages"] = json!([neighbor_row, deleted_row, source_row]);
        let both = observed(vec![source, neighbor]);
        assert!(matches_order(&content, &both, true).unwrap());
        assert!(!matches_order(&content, &single, true).unwrap());
        assert!(!matches_order(&content, &observed(vec![neighbor, source]), true).unwrap());
        assert!(!matches_order(&content, &both, false).unwrap());
        content["fileType"] = json!("pdf");
        assert!(!matches_order(&content, &both, true).unwrap());
        assert!(!eligible(&content, &source_row, true));
        assert!(eligible(&content, &neighbor_row, true));
        content["fileType"] = json!("notebook");

        for unknown in [Value::Null, json!({}), json!({"value": "unknown"})] {
            content["cPages"]["pages"][1]["deleted"] = unknown;
            assert!(matches_order(&content, &both, true).is_err());
        }
        content["cPages"]["pages"][1] = deleted_row;
        content["cPages"]["pages"][2]["deleted"] = Value::Null;
        assert!(matches_order(&content, &both, true).is_err());
        content["cPages"]["pages"][2] = source_row.clone();
        content["cPages"]["pages"][0]["idx"]["value"] = json!("a");
        assert!(matches_order(&content, &both, true).is_err());
        content["cPages"]["pages"] = json!([neighbor_row, source_row]);
        assert!(matches_order(&content, &both, true).unwrap());
        content["cPages"]["pages"] = json!([source_row, source_row]);
        assert!(matches_order(&content, &single, true).is_err());
        content["cPages"]["pages"][0]["deleted"]["value"] = json!(true);
        assert!(matches_order(&content, &single, true).is_err());
        content["cPages"]["pages"][0]["id"] = json!(source.to_string().to_ascii_uppercase());
        assert!(matches_order(&content, &single, true).is_err());
        content["cPages"]["pages"] = json!([source_row]);
        content["cPages"]["pages"][0]["deleted"]["value"] = json!(true);
        assert!(!matches_order(&content, &single, true).unwrap());
    }
}
