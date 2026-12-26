use anyhow::{ensure, Context, Result};
use remarkable_open_sdk::native_adapter::ReaderFacts;
use serde_json::Value;

#[cfg(test)]
use crate::device::native_page::eligible_page as eligible;
pub(super) use crate::device::native_page::OrdinaryPage;

pub(super) fn ordinary_page(
    content: &Value,
    facts: &ReaderFacts,
    installed: bool,
) -> Result<Option<OrdinaryPage>> {
    use crate::device::native_page::{is_format_one_pdf, legacy_pdf_mapping};

    if !portrait_best_fit(content) {
        return Ok(None);
    }
    if installed && is_format_one_pdf(content) {
        // A -1 redirect identifies an inserted page but has no per-page template evidence.
        return Ok(legacy_pdf_mapping(content, facts)?.map(|_| OrdinaryPage::OriginalPdf));
    }
    let Some((pages, page)) = visible_page(content, facts, installed)? else {
        return Ok(None);
    };
    crate::device::native_page::backing_page(content, pages, page, installed)
}

fn portrait_best_fit(content: &Value) -> bool {
    content["orientation"] == "portrait" && content["zoomMode"] == "bestFit"
}

/// A neighbor that stays in place needs only an explicit, valid assignment.
/// Reading or creating a patterned page additionally requires installed paper.
#[cfg(feature = "installed-resident-output")]
pub(super) fn notebook_template<'a>(
    content: &'a Value,
    facts: &ReaderFacts,
) -> Result<Option<&'a str>> {
    use crate::workflow::resident_source::original_pdf::saved_notebook::valid_template_stem;

    if content["fileType"] != "notebook" || !portrait_best_fit(content) {
        return Ok(None);
    }
    let Some((_, page)) = visible_page(content, facts, true)? else {
        return Ok(None);
    };
    if crate::device::native_page::page_deleted(page)? || page.get("redir").is_some() {
        return Ok(None);
    }
    Ok(page["template"]["value"]
        .as_str()
        .filter(|stem| valid_template_stem(stem)))
}

#[cfg(feature = "installed-resident-output")]
pub(super) fn installed_paper<'a>(
    _root: &std::path::Path,
    owner: (u32, u32),
    content: &'a Value,
    facts: &ReaderFacts,
) -> Result<Option<&'a str>> {
    let Some(stem) = notebook_template(content, facts)? else {
        return Ok(None);
    };
    if stem == "Blank" {
        return Ok(Some(stem));
    }

    // The editor supplies the rendered pixels. Firmware 3.29 installs native
    // .template files rather than the SVG/PNG assets used for offline rendering.
    #[cfg(not(test))]
    let dir = std::path::Path::new(
        crate::workflow::resident_source::original_pdf::saved_notebook::TEMPLATES,
    );
    #[cfg(test)]
    let dir = _root.join("templates");
    let load = |name: &str| -> Result<Value> {
        let bytes = super::NativeOutputBackend::read_native_asset(
            &dir.join(name),
            1024 * 1024,
            owner,
            false,
        )?
        .context("installed notebook paper missing")?;
        Ok(crate::config::inspection::strict_json(&bytes)?)
    };
    let registry = load("templates.json")?;
    if !registry["templates"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|entry| entry["filename"] == stem))
    {
        return Ok(None);
    }
    let paper = load(&format!("{stem}.template"))?;
    Ok((paper["orientation"] == "portrait").then_some(stem))
}

#[cfg(feature = "installed-resident-output")]
pub(super) fn inherited_paper(
    root: &std::path::Path,
    owner: (u32, u32),
    content: &Value,
    target: &ReaderFacts,
) -> Result<bool> {
    let Some(stem) = installed_paper(root, owner, content, target)? else {
        return Ok(false);
    };
    let Some(pair) = target
        .order()
        .windows(2)
        .find(|pair| pair[1] == target.page().page)
    else {
        return Ok(false);
    };
    let left = ReaderFacts::new(
        remarkable_open_sdk::PageKey {
            document: target.page().document,
            page: pair[0],
        },
        target.order().to_vec(),
    )
    .map_err(|error| anyhow::anyhow!("inserted page source: {error:?}"))?;
    Ok(notebook_template(content, &left)? == Some(stem))
}

fn visible_page<'a>(
    content: &'a Value,
    facts: &ReaderFacts,
    installed: bool,
) -> Result<Option<(&'a [Value], &'a Value)>> {
    let pages = content["cPages"]["pages"]
        .as_array()
        .context("native page array absent")?;
    if !order_matches(content, pages, facts, installed)? {
        return Ok(None);
    }
    let page_id = facts.page().page.to_string();
    let page = pages
        .iter()
        .find(|p| p["id"] == page_id)
        .context("native page absent")?;
    Ok(Some((pages, page)))
}

fn order_matches(
    content: &Value,
    pages: &[Value],
    facts: &ReaderFacts,
    installed: bool,
) -> Result<bool> {
    let notebook = content["fileType"] == "notebook";
    if installed
        && (notebook || content["fileType"] == "pdf")
        && pages
            .iter()
            .any(|page| page.get("idx").is_some() || page.get("deleted").is_some())
    {
        use crate::device::native_page::page_deleted;
        let page_id = facts.page().page.to_string();
        let mut seen_source = false;
        for entry in pages {
            if entry["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(&page_id))
            {
                ensure!(!seen_source, "duplicate selected page");
                seen_source = true;
            }
        }
        // Unindexed PDF tables keep their saved array order.
        if !notebook && pages.iter().all(|entry| entry.get("idx").is_none()) {
            let mut expected = facts.order().iter();
            for entry in pages {
                if !page_deleted(entry)?
                    && !expected
                        .next()
                        .is_some_and(|id| entry["id"] == id.to_string())
                {
                    return Ok(false);
                }
            }
            return Ok(expected.next().is_none());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_placement_recognizes_original_pages_in_both_pdf_formats() {
        use remarkable_open_sdk::{PageKey, Uuid};
        use serde_json::json;

        let document = Uuid::parse("00000000-0000-0000-0000-000000000001").unwrap();
        let left = Uuid::parse("00000000-0000-0000-0000-000000000002").unwrap();
        let right = Uuid::parse("00000000-0000-0000-0000-000000000003").unwrap();
        let facts = ReaderFacts::new(
            PageKey {
                document,
                page: right,
            },
            vec![left, right],
        )
        .unwrap();
        let mut legacy = json!({
            "fileType":"pdf", "formatVersion":1, "orientation":"portrait", "zoomMode":"bestFit",
            "pageCount":2, "originalPageCount":2, "pages":[left.to_string(),right.to_string()],
            "redirectionPageMap":[0,1]
        });
        assert_eq!(
            ordinary_page(&legacy, &facts, true).unwrap(),
            Some(OrdinaryPage::OriginalPdf)
        );
        assert!(ordinary_page(&legacy, &facts, false).is_err());
        legacy["orientation"] = json!("landscape");
        assert_eq!(ordinary_page(&legacy, &facts, true).unwrap(), None);
        legacy["orientation"] = json!("portrait");
        legacy["redirectionPageMap"] = json!([0, -1]);
        assert_eq!(ordinary_page(&legacy, &facts, true).unwrap(), None);
        legacy["redirectionPageMap"] = json!([0, 1]);
        legacy["pages"].as_array_mut().unwrap().reverse();
        assert!(ordinary_page(&legacy, &facts, true).is_err());
        legacy["cPages"] = Value::Null;
        assert!(ordinary_page(&legacy, &facts, true).is_err());

        let mut modern = json!({"fileType":"pdf","orientation":"portrait","zoomMode":"bestFit","cPages":{
            "original":{"value":2},
            "pages":[{"id":left.to_string(),"redir":{"value":0}},
                     {"id":right.to_string(),"redir":{"value":1}}]
        }});
        assert_eq!(
            ordinary_page(&modern, &facts, true).unwrap(),
            Some(OrdinaryPage::OriginalPdf)
        );
        modern["cPages"]["pages"][1]["redir"] = json!({"value":0});
        assert_eq!(ordinary_page(&modern, &facts, true).unwrap(), None);
        modern["cPages"]["pages"][1]
            .as_object_mut()
            .unwrap()
            .remove("redir");
        assert_eq!(
            ordinary_page(&modern, &facts, true).unwrap(),
            Some(OrdinaryPage::InsertedPdfNote)
        );
        assert_eq!(ordinary_page(&modern, &facts, false).unwrap(), None);
        modern["cPages"]["pages"][1]["template"] = json!({"value":"Blank"});
        assert_eq!(ordinary_page(&modern, &facts, true).unwrap(), None);

        // This unindexed table retains array order even with explicit deletion flags.
        modern["cPages"]["pages"][1] =
            json!({"id": right.to_string(), "deleted": {"value": false}, "redir": {"value": 1}});
        modern["cPages"]["pages"].as_array_mut().unwrap().insert(
            1,
            json!({"id": "00000000-0000-0000-0000-000000000004", "deleted": {"value": true}, "redir": {"value": 1}}),
        );
        assert_eq!(
            ordinary_page(&modern, &facts, true).unwrap(),
            Some(OrdinaryPage::OriginalPdf)
        );
    }

    #[test]
    fn installed_pdf_uses_the_visible_order_after_a_note_is_inserted() {
        use remarkable_open_sdk::{PageKey, Uuid};
        use serde_json::json;

        let document = Uuid::parse("00000000-0000-0000-0000-000000000001").unwrap();
        let original = Uuid::parse("00000000-0000-0000-0000-000000000002").unwrap();
        let note = Uuid::parse("00000000-0000-0000-0000-000000000003").unwrap();
        let facts = |page, order| ReaderFacts::new(PageKey { document, page }, order).unwrap();
        let original_facts = facts(original, vec![original, note]);
        let note_facts = facts(note, vec![original, note]);
        let mut content = json!({
            "fileType": "pdf", "orientation": "portrait", "zoomMode": "bestFit",
            "cPages": {"original": {"value": 2}, "pages": [
                {"id": note.to_string(), "idx": {"value": "b"}, "redir": null},
                {"id": "00000000-0000-0000-0000-000000000004",
                 "idx": {"value": "c"}, "deleted": {"value": true}, "redir": {"value": 1}},
                {"id": original.to_string(), "idx": {"value": "a"},
                 "deleted": {"value": false}, "redir": {"value": 0}}
            ]}
        });
        assert_eq!(
            ordinary_page(&content, &original_facts, true).unwrap(),
            Some(OrdinaryPage::OriginalPdf)
        );
        assert_eq!(
            ordinary_page(&content, &note_facts, true).unwrap(),
            Some(OrdinaryPage::InsertedPdfNote)
        );
        let stale = facts(note, vec![note, original]);
        assert_eq!(ordinary_page(&content, &stale, true).unwrap(), None);
        assert_eq!(
            ordinary_page(&content, &original_facts, false).unwrap(),
            None
        );

        content["cPages"]["pages"][0]["redir"] = json!({"value": 0});
        assert_eq!(ordinary_page(&content, &note_facts, true).unwrap(), None);
        content["cPages"]["pages"][0]["redir"] = json!({"value": null});
        assert!(ordinary_page(&content, &note_facts, true).is_err());
        content["cPages"]["pages"][0]["redir"] = Value::Null;
        content["cPages"]["pages"][2]["redir"] = Value::Null;
        assert_eq!(ordinary_page(&content, &note_facts, true).unwrap(), None);
    }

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

        // A one-page notebook on 3.29 retained the removed successor as a
        // second indexed row with an integer tombstone.
        let mut saved = json!({
            "fileType":"notebook", "orientation":"portrait", "zoomMode":"bestFit",
            "pageCount":1, "cPages":{"pages":[
                {"id":source.to_string(), "idx":{"value":"ba"}, "template":{"value":"Blank"}},
                {"id":removed, "idx":{"value":"bb"}, "deleted":{"timestamp":"1:1","value":1}}
            ]}
        });
        assert_eq!(
            ordinary_page(&saved, &single, true).unwrap(),
            Some(OrdinaryPage::Notebook)
        );
        assert_eq!(
            crate::device::native_page::ordered_pages(&saved)
                .unwrap()
                .len(),
            1
        );
        #[cfg(feature = "installed-resident-output")]
        assert!(
            crate::device::native_page::page_marked_deleted(&saved, removed.parse().unwrap())
                .unwrap()
        );
        saved["cPages"]["pages"][0]["deleted"] = json!({"value": 0});
        assert_eq!(
            ordinary_page(&saved, &single, true).unwrap(),
            Some(OrdinaryPage::Notebook)
        );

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
        for unknown in [
            Value::Null,
            json!({}),
            json!({"value": "unknown"}),
            json!({"value": "1"}),
            json!({"value": 2}),
        ] {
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
