use super::{
    digest, format_answer_after_question, format_question, native_text, read_revision_at,
    return_question_position, Result, Uuid,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};

#[test]
fn confirmed_title_and_visible_notice_accept_only_the_next_top_edit() -> Result<()> {
    use super::super::{
        tests::staged_question_scene, Keyboard, Notebook, SceneEvents, Selection, StockCursor,
        StockOutputTarget, StockWrite, SAVE_BUDGET,
    };
    use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
    use std::time::Instant;

    let id = || PageUuid::parse(&Uuid::new_v4().to_string()).unwrap();
    let key = PageKey {
        document: id(),
        page: id(),
    };
    let opened = Selection {
        facts: ReaderFacts::new(key, vec![id(), key.page, id()]).unwrap(),
        session: "stock-session".into(),
        visit: "new-page".into(),
        template: "Blank".into(),
        pdf: None,
    };
    let root = std::env::temp_dir().join(format!("stock-draft-{}", Uuid::new_v4()));
    let directory = root.join(key.document.to_string());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let result = (|| -> Result<()> {
        let notebook = Notebook::fixture(root.clone());
        let path = notebook.scene_path(&opened)?;
        let metadata = fs::metadata(&directory)?;
        let target = StockOutputTarget {
            notebook: &notebook,
            opened: &opened,
            baseline: None,
            inserted: true,
        };
        let binding = Uuid::new_v4();
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let notice = format!(
            "{}{}",
            format_question("24 / 6?"),
            format_answer_after_question(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE)
        );
        for history in ["", notice.as_str()] {
            let text = format!("{title}\n\n{history}");
            let scene = staged_question_scene(&text);
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)?
                .write_all(&scene)?;
            let mut output = StockWrite {
                keyboard: Keyboard::try_new(true, true)?,
                watch: SceneEvents::new(path.clone())?,
                path: path.clone(),
                scene_owner: (metadata.uid(), metadata.gid()),
                cursor: StockCursor::Body,
                heading: None,
                before_paragraphs: 2,
            };
            let baseline = output.wait_for_draft_baseline(
                &target,
                binding,
                None,
                &text,
                Instant::now() + SAVE_BUDGET,
                &mut || Ok(()),
            )?;
            assert_eq!(baseline.observation.content_revision, Some(digest(&scene)));
            assert_eq!(baseline.observation.evidence_procedure, super::PROCEDURE);
            assert!(baseline
                .draft(binding, &baseline.observation, &scene)?
                .is_none());
            let draft = "  Explain this\n\n";
            let edited = staged_question_scene(&format!("{title}\n\n{draft}{history}"));
            let current = super::stock_observation(&opened, digest(&edited))?;
            assert_eq!(
                baseline.draft(binding, &current, &edited)?.as_deref(),
                Some(draft)
            );
            assert!(baseline.draft(Uuid::new_v4(), &current, &edited)?.is_none());
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn stock_typed_return_targets_the_top_question_and_preserves_history_and_ink() -> Result<()> {
    let title = crate::conversation_layout::CONVERSATION_TITLE;
    let question = "Double that.";
    let prefix = format!("{title}\n\n{}", format_question(question));
    let history = "Q: What is 24 / 6?\n\nA: 4\n";
    let tail = format_answer_after_question("8");

    // Keep one real pen stroke among the non-text scene records while using
    // the standard staged-question fixture for the managed text.
    let ink = include_bytes!("../../../../../tests/fixtures/notebook-ink/pens-small.rm");
    let mut blocks = &ink[43..];
    let stroke = loop {
        let size = u32::from_le_bytes(blocks[..4].try_into()?) as usize;
        let (block, rest) = blocks.split_at(8 + size);
        if block[7] == 5 {
            break block;
        }
        blocks = rest;
    };
    let scene = |text: &str| {
        let mut bytes = super::super::tests::staged_question_scene(text);
        bytes.extend_from_slice(stroke);
        bytes
    };
    let original = scene(&format!("{prefix}{history}"));
    let previous = native_text::read(&original)?;
    let (cursor, before_paragraphs) = return_question_position(&previous, question)?;
    assert_eq!(cursor, prefix.len());
    assert_eq!(before_paragraphs, 3);
    assert!(return_question_position(&previous, "What is 24 / 6?").is_err());
    assert!(return_question_position(&previous, "Double that").is_err());

    let directory = std::env::temp_dir().join(format!("stock-typed-return-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let path = directory.join("answer.rm");
    let result = (|| -> Result<()> {
        let saved = scene(&format!("{prefix}{tail}{history}"));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(&saved)?;
        let metadata = fs::metadata(&path)?;
        let owner = (metadata.uid(), metadata.gid());
        let baseline = digest(&original);
        let readback = || {
            read_revision_at(
                &path,
                owner,
                Some(&baseline),
                Some(&previous),
                &tail,
                false,
                before_paragraphs,
            )
        };
        let (revision, page) = readback()?.expect("complete saved answer");
        assert_eq!(revision, digest(&saved));
        let binding_revision = Uuid::new_v4();
        let baseline = super::StockTypedBaseline {
            binding_revision,
            observation: super::SourceObservation {
                document: Uuid::new_v4(),
                page: Uuid::new_v4(),
                visit: "answer visit".into(),
                session: "tablet session".into(),
                content_revision: Some(revision),
                order_revision: None,
                capability_revision: super::PROCEDURE.into(),
                evidence_procedure: crate::conversation::STOCK_SUBMITTED_READBACK.into(),
            },
            page,
        };
        assert!(baseline
            .draft(binding_revision, &baseline.observation, &saved)?
            .is_none());

        let draft = "  double that again\n\n";
        let prior = baseline.page.text();
        let (_, old_history) = prior.split_once("\n\n").unwrap();
        let edited = scene(&format!("{title}\n\n{draft}{old_history}"));
        let current = super::SourceObservation {
            content_revision: Some(digest(&edited)),
            evidence_procedure: super::PROCEDURE.into(),
            ..baseline.observation.clone()
        };
        assert_eq!(
            baseline
                .draft(binding_revision, &current, &edited)?
                .as_deref(),
            Some(draft)
        );
        assert!(baseline.draft(Uuid::new_v4(), &current, &edited)?.is_none());
        for other in [
            super::SourceObservation {
                document: Uuid::new_v4(),
                ..current.clone()
            },
            super::SourceObservation {
                page: Uuid::new_v4(),
                ..current.clone()
            },
            super::SourceObservation {
                visit: "new visit".into(),
                ..current.clone()
            },
            super::SourceObservation {
                session: "new session".into(),
                ..current.clone()
            },
        ] {
            assert!(baseline.draft(binding_revision, &other, &edited)?.is_none());
        }

        fs::write(
            &path,
            scene(&format!(
                "{prefix}{tail}{}",
                history.replace("A: 4", "A: 5")
            )),
        )?;
        assert!(
            readback().is_err(),
            "changed earlier answer must not settle"
        );

        fs::write(&path, &saved[..saved.len() - stroke.len()])?;
        assert!(readback().is_err(), "missing pen stroke must not settle");
        Ok(())
    })();
    let clean_file = fs::remove_file(path);
    let clean_directory = fs::remove_dir(directory);
    result
        .and(clean_file.map_err(Into::into))
        .and(clean_directory.map_err(Into::into))
}
