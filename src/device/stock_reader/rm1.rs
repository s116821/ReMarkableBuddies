//! Development-only observation of a saved page. Neither the snapshot nor the
//! render establishes which view the stock editor is showing.
use super::*;
use crate::retrieval::notebook::saved_render::render_rm1_observation;

pub(in crate::device) fn observe_rm1_source(
    input: &mut RequestInput,
    services: impl Fn() -> Result<()>,
) -> Result<()> {
    crate::device::require_rm1_profile()?;
    input.require_rm1_quiet()?;
    let proc = Path::new("/proc");
    let session = native_page::xochitl_session(proc)?;
    let notebook = Notebook {
        root: ROOT.into(),
        settings: SETTINGS.into(),
        usage: NotebookUse::Rm1Observation,
    };
    observe(
        &notebook,
        &session,
        services,
        || {
            crate::device::require_rm1_profile()?;
            ensure!(
                native_page::xochitl_session(proc)? == session,
                "RM1 stock session changed"
            );
            input.require_rm1_quiet()
        },
        render,
    )
}

fn render(scene: &[u8], default_text_layout: bool) -> Result<()> {
    // Keep the render and both local requests inside the saved-source guards.
    let png = render_rm1_observation(scene, default_text_layout)?;
    crate::workflow::prepare_rm1_inputs(&png)
}

fn supported_content(value: &serde_json::Value) -> bool {
    value["formatVersion"].as_u64() == Some(2)
        && value["customZoomOrientation"] == "portrait"
        && value["customZoomPageWidth"].as_f64() == Some(1404.0)
        && value["customZoomPageHeight"].as_f64() == Some(1872.0)
        && value["customZoomCenterX"].as_f64() == Some(0.0)
        && value["customZoomCenterY"].as_f64() == Some(936.0)
        && value["customZoomScale"].as_f64() == Some(1.0)
}

fn observe(
    notebook: &Notebook,
    session: &str,
    mut services: impl FnMut() -> Result<()>,
    mut input: impl FnMut() -> Result<()>,
    render_page: impl FnOnce(&[u8], bool) -> Result<()>,
) -> Result<()> {
    ensure!(
        notebook.usage == NotebookUse::Rm1Observation,
        "Expected RM1 observation only"
    );
    // Comparing only the Reader's default-layout flag would miss a change
    // between two non-default settings. Pin the complete parsed content and
    // its document path across all four fresh selection samples.
    let mut pinned = None;
    let mut capture = || {
        notebook.read_between_selection_samples(
            session.to_owned(),
            |path, limit| {
                let value = Rc::new(read_stock_metadata(path, limit)?);
                if path.extension().is_some_and(|ext| ext == "content") {
                    ensure!(
                        supported_content(&value),
                        "Unsupported RM1 notebook format or viewport"
                    );
                    let (original_path, original) =
                        pinned.get_or_insert_with(|| (path.to_owned(), Rc::clone(&value)));
                    ensure!(
                        original_path.as_path() == path && original.as_ref() == value.as_ref(),
                        "RM1 saved notebook content changed"
                    );
                }
                Ok(value)
            },
            |source| {
                let page = Selection::page_key(source)?;
                notebook.read_scene(page)?.context("RM1 saved scene absent")
            },
        )
    };
    // Inspect the pair retained before input, then drain any events
    // queued during those reads before accepting this boundary.
    let mut check = || {
        services()?;
        input()
    };
    check()?;
    let before = capture()?;
    check()?;
    render_page(&before.2, before.1)?;
    check()?;
    ensure!(
        capture()? == before,
        "RM1 saved source changed during render"
    );
    check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    // RM1 3.29.1.0 saved layout with fresh IDs and the existing public ink
    // fixture. The original imported page has no text root and lineHeight -1.
    const INK: &[u8] = include_bytes!("../../../tests/fixtures/notebook-ink/pens-small.rm");

    struct Fixture {
        notebook: Notebook,
        content: PathBuf,
        metadata: PathBuf,
        scene: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let document = Uuid::new_v4();
            let page = Uuid::new_v4();
            let root = std::env::temp_dir().join(format!("rm1-stock-{}", Uuid::new_v4()));
            fs::create_dir(&root)?;
            let mut notebook = Notebook::fixture(root.clone());
            notebook.usage = NotebookUse::Rm1Observation;
            let directory = root.join(document.to_string());
            let fixture = Self {
                notebook,
                content: root.join(format!("{document}.content")),
                metadata: root.join(format!("{document}.metadata")),
                scene: directory.join(format!("{page}.rm")),
            };
            fs::create_dir(directory)?;
            fs::write(
                &fixture.notebook.settings,
                format!("[General]\nLastOpen=@ByteArray({document})\n"),
            )?;
            fs::write(
                &fixture.metadata,
                br#"{"type":"DocumentType","lastOpenedPage":0}"#,
            )?;
            fs::write(
                &fixture.content,
                serde_json::to_vec(&json!({
                    "fileType": "notebook", "formatVersion": 2, "pageCount": 2,
                    "orientation": "portrait", "zoomMode": "bestFit",
                    "customZoomOrientation": "portrait", "lineHeight": -1,
                    "customZoomPageWidth": 1404, "customZoomPageHeight": 1872,
                    "customZoomCenterX": 0, "customZoomCenterY": 936, "customZoomScale": 1,
                    "cPages": {
                        "lastOpened": {"value": page, "timestamp": "1:3"},
                        "pages": [
                            {"id": page, "idx": {"value": "ba"}, "template": {"value": "Blank"}},
                            {"id": Uuid::new_v4(), "idx": {"value": "bb"}, "template": {"value": "Blank"}}
                        ]
                    }
                }))?,
            )?;
            fs::write(&fixture.scene, INK)?;
            Ok(fixture)
        }

        fn change(&self, edit: impl FnOnce(&mut Value)) -> Result<()> {
            let mut content: Value = serde_json::from_slice(&fs::read(&self.content)?)?;
            edit(&mut content);
            fs::write(&self.content, serde_json::to_vec(&content)?)?;
            Ok(())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.notebook.root);
        }
    }

    #[test]
    fn rm1_brackets_the_real_blank_ink_render() -> Result<()> {
        let fixture = Fixture::new()?;
        let mut checks = 0;
        observe(
            &fixture.notebook,
            "17:2",
            || Ok(()),
            || {
                checks += 1;
                Ok(())
            },
            |scene, default_layout| {
                assert!(scene == INK);
                assert!(!default_layout);
                render(scene, default_layout)
            },
        )?;
        assert_eq!(checks, 4);
        fs::write(&fixture.scene, b"truncated")?;
        assert!(observe(&fixture.notebook, "17:2", || Ok(()), || Ok(()), render).is_err());
        Ok(())
    }

    #[test]
    fn rm1_viewport_requires_each_exact_numeric_field() -> Result<()> {
        let fixture = Fixture::new()?;
        let mut content: Value = serde_json::from_slice(&fs::read(&fixture.content)?)?;
        assert!(supported_content(&content));
        for (field, expected) in [
            ("customZoomPageWidth", 1404.0),
            ("customZoomPageHeight", 1872.0),
            ("customZoomCenterX", 0.0),
            ("customZoomCenterY", 936.0),
            ("customZoomScale", 1.0),
        ] {
            content.as_object_mut().unwrap().remove(field);
            assert!(!supported_content(&content));
            for invalid in [
                Value::Null,
                json!(expected.to_string()),
                json!(expected + 0.001),
            ] {
                content[field] = invalid;
                assert!(!supported_content(&content));
            }
            content[field] = json!(expected);
            assert!(supported_content(&content));
        }
        Ok(())
    }

    #[test]
    fn rm1_refuses_other_sources_before_render_even_with_pdf_enabled() -> Result<()> {
        let changes: &[fn(&mut Value)] = &[
            |v| v["fileType"] = json!("pdf"),
            |v| v["formatVersion"] = json!(1),
            |v| {
                v.as_object_mut().unwrap().remove("formatVersion");
            },
            |v| v["orientation"] = json!("landscape"),
            |v| v["customZoomOrientation"] = json!("landscape"),
            |v| {
                v.as_object_mut().unwrap().remove("customZoomOrientation");
            },
            |v| v["zoomMode"] = json!("customFit"),
            |v| v["cPages"]["pages"][0]["template"]["value"] = json!("Lines"),
        ];
        for edit in changes {
            let fixture = Fixture::new()?;
            fixture.change(edit)?;
            assert!(observe(
                &fixture.notebook,
                "17:2",
                || Ok(()),
                || Ok(()),
                |_, _| { panic!("unsupported page reached rendering") }
            )
            .is_err());
        }
        Ok(())
    }

    #[test]
    fn rm1_rejects_scene_visit_layout_order_or_index_changes_during_render() -> Result<()> {
        let changes: &[fn(&Fixture) -> Result<()>] = &[
            |f| {
                fs::write(&f.scene, b"replacement")?;
                Ok(())
            },
            |f| f.change(|v| v["cPages"]["lastOpened"]["timestamp"] = json!("1:4")),
            |f| f.change(|v| v["lineHeight"] = json!(70)),
            |f| f.change(|v| v["cPages"]["pages"][1]["id"] = json!(Uuid::new_v4())),
            |f| {
                fs::write(
                    &f.metadata,
                    br#"{"type":"DocumentType","lastOpenedPage":1}"#,
                )?;
                Ok(())
            },
        ];
        for edit in changes {
            let fixture = Fixture::new()?;
            let mut changed = false;
            let result = observe(
                &fixture.notebook,
                "17:2",
                || Ok(()),
                || Ok(()),
                |_, _| {
                    edit(&fixture)?;
                    changed = true;
                    Ok(())
                },
            );
            assert!(changed && result.is_err());
        }
        Ok(())
    }

    #[test]
    fn rm1_refuses_service_or_input_loss_at_each_saved_source_boundary() -> Result<()> {
        use std::cell::Cell;
        let fixture = Fixture::new()?;
        // A service sample must precede each quiet-input check, even after
        // rendering and the final scene comparison. No retry on either loss.
        for lost_at in 1..=8 {
            let samples = Cell::new(0);
            let sample = |service: bool| {
                let n = samples.get() + 1;
                samples.set(n);
                assert_eq!(service, n % 2 == 1);
                ensure!(n != lost_at, "lost service or input");
                Ok(())
            };
            let mut rendered = false;
            let result = observe(
                &fixture.notebook,
                "17:2",
                || sample(true),
                || sample(false),
                |_, _| {
                    rendered = true;
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert_eq!(samples.get(), lost_at);
            assert_eq!(rendered, lost_at > 4);
        }
        Ok(())
    }
}
