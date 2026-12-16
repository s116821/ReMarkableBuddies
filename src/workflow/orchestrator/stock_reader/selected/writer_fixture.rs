//! Saved page fixture with the stock changes made when Buddy opens its answer.
use super::super::stock_source_images;
use crate::{
    conversation::{
        Ledger, SelectedAdmission, SelectedBindingCandidate, SelectedWriterAcknowledgment,
        SourceObservation,
    },
    device::stock_reader::{CapturedSource, Notebook},
    note_export::dispatch::ConfiguredDestination,
    storage::{selection::SelectionToken, sync::selected::ReaderPreferences, Uuid},
    workflow::orchestrator::current_page_writer::NoteExport,
};
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PageFormat {
    Notebook,
    Pdf,
}

pub(crate) fn capture(
    root: &Path,
    source: &SourceObservation,
    answer: Uuid,
    format: PageFormat,
) -> Result<(Notebook, CapturedSource, PathBuf)> {
    use serde_json::json;
    let document = source.document;
    let page = source.page;
    fs::create_dir_all(root.join(document.to_string()))?;
    let notebook = Notebook::fixture(root.to_path_buf());
    let settings = root.join("xochitl.conf");
    fs::write(
        &settings,
        format!("[General]\nLastOpen=@ByteArray({document})\n"),
    )?;
    fs::write(
        root.join(format!("{document}.metadata")),
        br#"{"type":"DocumentType","lastOpenedPage":0}"#,
    )?;
    let path = root.join(format!("{document}.content"));
    let mut content = json!({"fileType":"notebook","orientation":"portrait","zoomMode":"bestFit",
        "cPages":{"lastOpened":{"value":page,"timestamp":"1:2"},
            "pages":[{"id":page,"idx":{"value":"a"},"template":{"value":"Blank"}}]}});
    let ink_path = root.join(format!("{document}/{page}.rm"));
    fs::write(
        &ink_path,
        include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm"),
    )?;
    let changed_path = if format == PageFormat::Pdf {
        content["fileType"] = json!("pdf");
        content["cPages"]["original"] = json!({"value":2});
        content["cPages"]["pages"][0]["redir"] = json!({"value":1});
        let pdf_path = root.join(format!("{document}.pdf"));
        fs::write(
            &pdf_path,
            include_bytes!("../../../../../tests/fixtures/stock-pdf/page-turn.pdf"),
        )?;
        pdf_path
    } else {
        ink_path
    };
    fs::write(&path, serde_json::to_vec(&content)?)?;
    let captured = notebook.read_saved_capture("17:2")?;
    // The real save happens after the conversation page has been inserted.
    content["cPages"]["pages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":answer,"idx":{"value":"b"},"template":{"value":"Blank"}}));
    fs::write(&path, serde_json::to_vec(&content)?)?;
    fs::write(
        settings,
        format!("[General]\nLastOpen=@ByteArray({})\n", Uuid::new_v4()),
    )?;
    Ok((notebook, captured, changed_path))
}

pub(crate) fn rendered_png(capture: &CapturedSource) -> Result<Vec<u8>> {
    Ok(stock_source_images(
        capture,
        Instant::now() + Duration::from_secs(30),
        &mut || Ok(()),
    )?
    .0
    .png)
}

pub(crate) fn save_page(
    ledger: &Ledger,
    selected: (&SelectedAdmission, &ReaderPreferences),
    binding: &SelectedBindingCandidate,
    token: SelectionToken,
    draft: &SelectedWriterAcknowledgment,
    (notebook, capture, regional): (&Notebook, &CapturedSource, bool),
    destination: ConfiguredDestination,
) -> (SelectionToken, &'static str) {
    super::save::stock_note(
        ledger,
        selected,
        binding,
        token,
        draft,
        (
            notebook,
            super::save::Save {
                choice: NoteExport::Update,
                regional,
                capture,
            },
        ),
        || Ok(destination),
    )
}
