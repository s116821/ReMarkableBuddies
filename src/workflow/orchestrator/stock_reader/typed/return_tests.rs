use super::super::{
    tests::staged_question_scene, Keyboard, Ledger, Notebook, ReaderReadback, SavedText,
    SceneEvents, Selection, StockCursor, StockOutputTarget, StockScene, StockTypedBaseline,
    StockWrite, SAVE_BUDGET,
};
use super::{
    digest, format_answer_after_question, format_question, native_text, read_revision_at,
    return_question_position, stock_observation, EditAction, Result, TypedReadback, Uuid,
};
use crate::storage::{Store, StorePaths};
use remarkable_open_sdk::{native_adapter::ReaderFacts, PageKey, Uuid as PageUuid};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    sync::Arc,
    time::Instant,
};

fn with_saved_page(
    test: impl FnOnce(
        &StockOutputTarget<'_>,
        &dyn Fn(&[u8]) -> Result<StockWrite>,
        &dyn Fn(Uuid, &str, &[u8]) -> Result<StockTypedBaseline>,
    ) -> Result<()>,
) -> Result<()> {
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
        let ledger = Ledger::new(Arc::new(Store::open(StorePaths {
            data: root.join("data"),
            cache: root.join("cache"),
            credentials: root.join("credentials"),
        })?));
        let pages = opened
            .order()
            .into_iter()
            .enumerate()
            .map(|(i, id)| {
                json!({
                    "id": id, "idx": {"value": i.to_string()}, "template": {"value": "Blank"}
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            root.join(format!("{}.metadata", key.document)),
            serde_json::to_vec(&json!({"type": "DocumentType"}))?,
        )?;
        fs::write(
            root.join(format!("{}.content", key.document)),
            serde_json::to_vec(&json!({
                "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                "cPages": {"pages": pages}
            }))?,
        )?;
        let path = notebook.scene_path(&opened)?;
        let metadata = fs::metadata(&directory)?;
        let target = StockOutputTarget {
            notebook: &notebook,
            opened: &opened,
            baseline: None,
            inserted: true,
        };
        let save = |scene: &[u8]| -> Result<StockWrite> {
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)?
                .write_all(scene)?;
            Ok(StockWrite {
                keyboard: super::ReplyKeyboard::new(Keyboard::try_new(true, true)?.into()),
                scene: StockScene {
                    watch: SceneEvents::new(path.clone())?,
                    path: path.clone(),
                    scene_owner: (metadata.uid(), metadata.gid()),
                    before_paragraphs: 2,
                },
                cursor: StockCursor::Body,
                heading: None,
            })
        };
        test(&target, &save, &|binding, expected, scene| {
            let revision = Uuid::new_v4();
            let title = super::super::stock_page_text(true, "");
            let (output, addition) = if let Some(notice) = expected
                .strip_prefix(&title)
                .filter(|body| body.starts_with("A: "))
            {
                let heading = staged_question_scene(&title);
                let mut output = save(&heading)?;
                output.remember_heading(&target, digest(&heading))?;
                (output, notice)
            } else {
                (save(&[])?, expected)
            };
            let mut pending = output.submitted(
                &target,
                None,
                addition.into(),
                binding,
                ReaderReadback::Baseline(revision),
            );
            let check = |session: &str| {
                assert_eq!(session, opened.session);
                Ok(())
            };
            assert!(pending.confirm(&notebook, &ledger, check)?.is_none());
            fs::write(&path, scene)?;
            let saved = pending
                .confirm(&notebook, &ledger, check)?
                .expect("saved presentation");
            assert_eq!(saved.root_revision, Some(revision));
            assert_eq!(saved.observation.content_revision, Some(digest(scene)));
            assert_eq!(saved.observation.evidence_procedure, super::PROCEDURE);
            assert_eq!(saved.page.text(), expected);
            Ok(saved)
        })
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn confirmed_title_and_visible_notice_accept_only_the_next_top_edit() -> Result<()> {
    with_saved_page(|target, _, present| {
        let binding = Uuid::new_v4();
        let title = crate::conversation_layout::CONVERSATION_TITLE;
        let notice = format!(
            "{}{}",
            format_question("24 / 6?"),
            format_answer_after_question(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE)
        );
        let notice_only = super::super::stock_question_notice(false, "24 ÷ 6?").unwrap();
        for history in ["", notice.as_str(), notice_only.as_str()] {
            let text = format!("{title}\n\n{history}");
            let scene = staged_question_scene(&text);
            let baseline = present(binding, &text, &scene)?;
            assert!(baseline
                .draft(binding, &baseline.observation, &scene)?
                .is_none());
            let draft = "  Explain this\n\n";
            let edited = staged_question_scene(&format!("{title}\n{draft}\n{history}"));
            let current = stock_observation(target.opened, digest(&edited))?;
            assert_eq!(
                baseline.draft(binding, &current, &edited)?.as_deref(),
                Some(draft)
            );
            assert!(baseline.draft(Uuid::new_v4(), &current, &edited)?.is_none());
            let together = present(binding, &text, &edited)?;
            assert_eq!(
                together.draft(binding, &current, &edited)?.as_deref(),
                Some(draft)
            );
        }
        Ok(())
    })
}

#[test]
fn stock_writer_draft_and_typed_save_notice_preserve_the_next_top_edit() -> Result<()> {
    use crate::{conversation_feedback, conversation_layout};
    with_saved_page(|target, save, present| {
        let title = conversation_layout::CONVERSATION_TITLE;
        let binding = Uuid::new_v4();
        let note = format!("# One\n\n{}", "24 ÷ 6 = 4. ".repeat(50).trim_end());
        let projected = conversation_layout::writer_draft_text(&note, None)?;
        let draft = super::format_exchange("Note", &projected);
        let insertion = super::typed_insertion(
            target.opened.facts.page(),
            title,
            "",
            &format_question("Note"),
            format_answer_after_question(&projected),
        )
        .expect("full Writer note fits one editor insertion");
        assert!(insertion.text.chars().count() > super::KEYBOARD_MAX_CHARACTERS);
        let first = format!("{title}\n\n{draft}");
        let initial = staged_question_scene(&format!(
            "{}{}{}",
            insertion.before, insertion.text, insertion.after
        ));
        assert_eq!(native_text::read(&initial)?.text(), first);
        assert!(conversation_layout::stock_draft_matches(
            &draft, "Note", &projected, &projected
        ));
        // A failed export still leaves a readable note above an earlier
        // handwritten exchange. A notice alone or an edited draft does not.
        use conversation_layout::writer_draft::{matches_transcript, EXPORT_UNCERTAIN};
        let prior = "About: arithmetic\nQ: What is this?\n\nA: 4\n";
        let visible = |text: &str| format!("Q: Note\n\nA: {EXPORT_UNCERTAIN}\n\n{text}\n{prior}");
        let readable = |text: &str| matches_transcript(text, "Note", &projected, &projected, true);
        assert!(readable(&visible(&projected)));
        assert!(readable(&format!("{draft}{prior}")));
        assert!(!readable(&visible("Full draft saved in Buddy history.")));
        assert!(!readable(&visible(&format!("{projected} edited"))));
        assert!(!conversation_layout::stock_draft_matches(
            &visible(&projected),
            "Note",
            &projected,
            &projected
        ));
        let edited = staged_question_scene(&format!("{title}\nrevise\n\n{draft}"));
        let writer = present(binding, &first, &edited)?;
        // The installed path uses the same writer and saved bytes, but its
        // completion belongs to the boot-qualified editor and runtime profile.
        let source = super::SourceObservation {
            session: format!("{}:{}", Uuid::new_v4(), target.opened.session),
            order_revision: None,
            capability_revision: digest(b"runtime profile"),
            evidence_procedure: "installed-saved-draft-v1".into(),
            ..writer.observation.clone()
        };
        let visit = super::TypedVisit::Native {
            edit_target: None,
            config: &crate::config::Config::default(),
            editor: target.opened.session.clone(),
            keyboard: super::ReplyKeyboard::new(Keyboard::try_new(true, true)?.into()),
            source: &source,
        };
        let saved = visit.observation(target.opened, digest(&edited), true)?;
        assert_eq!(
            saved,
            super::SourceObservation {
                content_revision: Some(digest(&edited)),
                evidence_procedure: crate::conversation::INSTALLED_SUBMITTED_READBACK.into(),
                ..source.clone()
            }
        );
        let mut reopened = target.opened.clone();
        reopened.session.push_str("-restarted");
        assert!(visit.observation(&reopened, digest(&edited), true).is_err());
        assert_eq!(
            writer
                .draft(binding, &writer.observation, &edited)?
                .as_deref(),
            Some("revise\n")
        );
        let reused = StockOutputTarget {
            notebook: target.notebook,
            opened: target.opened,
            baseline: Some(&initial),
            inserted: false,
        };
        for (request, notice) in [
            (
                "save that note",
                "Saved to your configured note destination.",
            ),
            ("revise", conversation_feedback::SAVED_DRAFT_NOTICE),
            ("why?", conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE),
        ] {
            let typed = staged_question_scene(&format!("{title}\n{request}\n\n{draft}"));
            let current = stock_observation(target.opened, digest(&typed))?;
            assert_eq!(
                writer.draft(binding, &current, &typed)?,
                Some(format!("{request}\n"))
            );

            // The editor has accepted the clear. Only the completed save on
            // this visit may let the submitted question proceed.
            let scene = save(&typed)?.scene;
            let path = scene.path;
            let mut clearing = true;
            let mut reads = 0;
            let (_, cleared) = super::confirm_cleared_draft(
                Some(scene.watch),
                Instant::now() + SAVE_BUDGET,
                &current,
                &writer.page,
                &format!("{request}\n"),
                || {
                    reads += 1;
                    let bytes = fs::read(&path)?;
                    Ok((stock_observation(target.opened, digest(&bytes))?, bytes))
                },
                || {
                    if std::mem::take(&mut clearing) {
                        fs::rename(&path, path.with_extension("old"))?;
                    } else if !path.exists() {
                        fs::write(&path, &initial)?;
                    }
                    Ok(())
                },
            )?;
            assert_eq!(cleared, initial);
            assert_eq!(reads, 1);

            let question = format_question(request);
            let partial = staged_question_scene(&format!("{title}\n\n{question}{draft}"));
            let mut writing = save(&cleared)?;
            fs::remove_file(&path)?;
            assert!(writing
                .observe_text(&reused, Some(&writer.page), SavedText::Exact(&question))?
                .is_none());
            fs::write(&path, &partial)?;
            let (seal, page) = writing
                .observe_text(&reused, Some(&writer.page), SavedText::Exact(&question))?
                .expect("saved question above the Writer draft");
            assert!(TypedReadback::after_save(
                &super::TypedVisit::Stock,
                EditAction::PresentUser,
                target.opened,
                &seal,
                page
            )?
            .into_baseline(binding)
            .is_none());

            let prefix = format!("{question}{}", format_answer_after_question(notice));
            let saved = staged_question_scene(&format!("{title}\nwhy?\n\n{prefix}{draft}"));
            let mut output = save(&saved)?;
            let (seal, page) = output.wait_for_submitted_text(
                &reused,
                Some(&writer.page),
                &prefix,
                Instant::now() + SAVE_BUDGET,
                &mut || Ok(()),
            )?;
            assert_eq!(seal, digest(&saved));
            let feedback = TypedReadback::after_save(
                &super::TypedVisit::Stock,
                EditAction::PresentFeedback,
                target.opened,
                &seal,
                page,
            )?;
            assert!(matches!(feedback, TypedReadback::Feedback(..)));
            // The fixture has no foreground selection. Only the originally
            // saved page can verify the notice, even if the user navigates.
            let recheck = |output: &mut StockWrite| {
                feedback.recheck(
                    target.notebook,
                    &initial,
                    &writer.page,
                    output,
                    &prefix,
                    |session| {
                        assert_eq!(session, target.opened.session);
                        Ok(())
                    },
                )
            };
            assert_eq!(recheck(&mut output)?.content_revision.as_ref(), Some(&seal));
            let changed = staged_question_scene(&format!("{title}\n\n{prefix}{draft}"));
            assert!(recheck(&mut save(&changed)?).is_err());
            let baseline = feedback
                .into_baseline(binding)
                .expect("verified feedback remains editable");
            assert_eq!(baseline.observation.evidence_procedure, super::PROCEDURE);
            crate::workflow::resident_source::editor::check_typed_listener(
                &first, &prefix, &baseline,
            )?;
            crate::workflow::resident_source::editor::check_failed_reply_subscription(&baseline)?;
            assert_eq!(
                baseline
                    .draft(binding, &baseline.observation, &saved)?
                    .as_deref(),
                Some("why?\n")
            );
        }
        Ok(())
    })
}

#[test]
fn stock_typed_return_targets_the_top_question_and_preserves_history_and_ink() -> Result<()> {
    let title = crate::conversation_layout::CONVERSATION_TITLE;
    let question = "Double 24 ÷ 6.";
    let staged = format_question(question);
    let prefix = format!("{title}\n\n{staged}");
    let history = "Q: What is 24 / 6?\n\nA: 4\n";
    let answer = "2 × 4 = 8";
    let tail = format_answer_after_question(answer);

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
    assert!(return_question_position(&previous, question, None).is_err());
    use super::super::revisit::{local_return_edit, question_boundary, return_edit};
    let target = PageKey {
        document: PageUuid::parse(&Uuid::new_v4().to_string()).unwrap(),
        page: PageUuid::parse(&Uuid::new_v4().to_string()).unwrap(),
    };
    assert!(!Keyboard::rm2_maps_text(question));
    assert!(!Keyboard::rm2_maps_text(answer));
    let question_edit =
        |prior: &str| super::typed_insertion(target, title, prior, "", staged.clone());
    let asked = question_edit(history).expect("native question");
    assert_eq!(asked.before, format!("{title}\n\n"));
    assert_eq!(asked.text, staged);
    assert_eq!(asked.after, history);
    assert_eq!(
        scene(&format!("{}{}{}", asked.before, asked.text, asked.after)),
        original
    );
    assert!(matches!(
        super::keyboard_after_question(&asked),
        StockCursor::EditorOnly
    ));
    let long = format_question(&"a".repeat(513));
    let long_edit = super::typed_insertion(target, title, history, "", long.clone())
        .expect("long native question");
    assert_eq!(long_edit.text, long);
    assert!(matches!(
        super::keyboard_after_question(&long_edit),
        StockCursor::EditorOnly
    ));
    let mut full_question = "a".repeat(60_000 - prefix.len());
    assert!(question_edit(&full_question).is_some());
    full_question.push('a');
    assert!(question_edit(&full_question).is_none());

    let insert = |prior: &str, reply: &str| {
        super::typed_insertion(
            target,
            title,
            prior,
            &staged,
            format_answer_after_question(reply),
        )
    };
    let native = insert(history, answer).expect("native math answer");
    assert_eq!(native.page, target);
    assert_eq!(native.before, prefix);
    assert_eq!(native.text, tail);
    assert_eq!(native.after, history);

    let mut longest = "×".repeat(260);
    longest.push_str("\n\nReferences:\nhttps://example.invalid/");
    longest.push_str(
        &"x".repeat(16_384 - staged.len() - format_answer_after_question(&longest).len()),
    );
    let limit = insert(history, &longest).expect("full Unicode exchange");
    assert_eq!(staged.len() + limit.text.len(), 16_384);
    assert_eq!(limit.text, format_answer_after_question(&longest));
    let returned = |page: &native_text::NativeText, reply: &str| {
        local_return_edit(target, page, question, reply, false, None)
    };
    let (resumed, before_paragraphs, notice) =
        returned(&previous, answer)?.expect("returned answer");
    assert!(!notice);
    assert_eq!(before_paragraphs, 3);
    assert_eq!(resumed.before, native.before);
    assert_eq!(resumed.text, native.text);
    assert_eq!(resumed.after, native.after);
    let (exact, _, notice) = returned(&previous, &longest)?.expect("full returned exchange");
    assert!(!notice);
    assert_eq!(exact.text, limit.text);
    longest.push('x');
    assert!(insert(history, &longest).is_none());
    let (feedback, _, notice) = returned(&previous, &longest)?.expect("notice fits");
    assert!(notice);
    assert_eq!(feedback.after, history);
    assert_eq!(
        feedback.text,
        format_answer_after_question(crate::conversation_feedback::SAVED_ANSWER_UNDISPLAYABLE)
    );
    let packed = native_text::read(&scene(&format!("{prefix}{full_question}")))?;
    assert!(returned(&packed, &longest)?.is_none());
    let mut full = "a".repeat(60_000 - prefix.len() - tail.len());
    assert!(insert(&full, answer).is_some());
    full.push('a');
    assert!(insert(&full, answer).is_none());

    let heading = format!("{title}\n\n");
    let first = native_text::read(&scene(&heading))?;
    let (edit, paragraphs) = return_edit(target, &first, question, answer, true, Some("About: 4"))?;
    assert_eq!(edit.before, heading);
    assert_eq!(paragraphs, 2);
    assert!(edit.after.is_empty());
    assert_eq!(edit.text, format!("About: 4\n{staged}{tail}"));
    assert!(return_edit(target, &first, question, answer, false, None).is_err());
    let changed = native_text::read(&scene(&format!("{heading}my draft")))?;
    assert!(return_edit(target, &changed, question, answer, true, None).is_err());
    assert_eq!(
        question_boundary(&previous, question, false)?,
        (prefix.clone(), history.into(), 3)
    );
    let labeled = format!("{title}\n\nAbout: 24 / 6\n{}", format_question(question));
    let page = native_text::read(&scene(&format!("{labeled}{history}")))?;
    assert_eq!(
        question_boundary(&page, question, true)?,
        (labeled, history.into(), 4)
    );
    assert!(question_boundary(&page, question, false).is_err());
    let short = "Double that.";
    let stock = super::typed_insertion(target, title, history, "", format_question(short)).unwrap();
    let ascii = native_text::read(&scene(&format!("{heading}{}{history}", stock.text)))?;
    let (cursor, paragraphs) = return_question_position(&ascii, short, None)?;
    assert_eq!(cursor, heading.len() + stock.text.len());
    assert_eq!(paragraphs, 3);
    assert!(
        matches!(super::keyboard_after_question(&stock), StockCursor::AfterHeading(steps) if steps == cursor)
    );
    assert_eq!(
        return_question_position(&ascii, short, Some("About: omitted"))?,
        (cursor, paragraphs)
    );
    assert!(return_question_position(&ascii, "What is 24 / 6?", None).is_err());
    assert!(return_question_position(&ascii, "Double that", None).is_err());

    let directory = std::env::temp_dir().join(format!("stock-typed-return-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    let path = directory.join("answer.rm");
    let result = (|| -> Result<()> {
        let saved = scene(&format!(
            "{}{}{}",
            resumed.before, resumed.text, resumed.after
        ));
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
                SavedText::SubmittedReply(&tail),
                false,
                before_paragraphs,
            )
        };
        let (revision, page) = readback()?.expect("complete saved answer");
        let shorter = native_text::read(&scene(&format!("{title}\n\n{history}")))?;
        use super::boundary::project_history;
        let id = || PageUuid::parse(&Uuid::new_v4().to_string()).unwrap();
        let span = remarkable_open_sdk::native_adapter::TextSpan {
            page: PageKey {
                document: id(),
                page: id(),
            },
            before: format!("{title}\n\n"),
            text: format!("{}{tail}", format_question(question)),
            after: history.into(),
        };
        assert_eq!(
            project_history(&page, &span, true, false)?.0.as_ref(),
            &shorter
        );
        assert_eq!(
            project_history(&shorter, &span, false, false)?.0.as_ref(),
            &shorter
        );
        assert!(project_history(&shorter, &span, true, false).is_err());
        let without_ink = native_text::read(&staged_question_scene(&shorter.text()))?;
        assert_ne!(
            project_history(&page, &span, true, false)?.0.as_ref(),
            &without_ink
        );
        let edited = native_text::read(&scene(&format!(
            "{title}\n\n{}",
            history.replace("A: 4", "A: 5")
        )))?;
        assert!(project_history(&edited, &span, false, false).is_err());
        assert_eq!(revision, digest(&saved));
        let binding_revision = Uuid::new_v4();
        let baseline = super::StockTypedBaseline {
            binding_revision,
            root_revision: None,
            writer_display: None,
            retained_draft: None,
            shared_history: None,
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

        let draft = "  double that again — please\n\n";
        // A failed reply can leave only the verified question below the
        // draft. Return must still target that input, never edited history.
        let waiting = StockTypedBaseline {
            observation: super::SourceObservation {
                content_revision: Some(digest(&original)),
                ..baseline.observation.clone()
            },
            page: previous.clone(),
            ..baseline.clone()
        };
        let typed = scene(&format!("{title}\n{draft}\n{staged}{history}"));
        let mut live = waiting.observation.clone();
        live.content_revision = Some(digest(&typed));
        assert!(waiting.protects_next_draft(&live, &typed, false)?);
        crate::workflow::resident_source::editor::check_failed_reply_subscription(&waiting)?;
        let changed = scene(&format!("{title}\n{draft}\n{staged}Edited."));
        live.content_revision = Some(digest(&changed));
        assert!(waiting.protects_next_draft(&live, &changed, true).is_err());

        let prior = baseline.page.text();
        let (_, old_history) = prior.split_once("\n\n").unwrap();
        let edited = scene(&format!("{title}\n{draft}\n{old_history}"));
        fs::write(&path, &edited)?;
        let (seal, projected) = readback()?.expect("answer and next edit saved together");
        assert_eq!(seal, digest(&edited));
        assert_eq!(projected, baseline.page);
        let together = StockTypedBaseline {
            observation: super::SourceObservation {
                content_revision: Some(seal.clone()),
                ..baseline.observation.clone()
            },
            ..baseline.clone()
        };
        let (full, composer) = together.history_scene(together.observation(), &edited)?;
        assert_eq!(composer, draft);
        assert!(baseline
            .history_scene(together.observation(), &edited)
            .is_err());
        let live = remarkable_open_sdk::native_adapter::TextSpan {
            before: format!("{title}\n{composer}\n"),
            ..span.clone()
        };
        let undone = native_text::read(&scene(&format!("{title}\n{draft}\n{history}")))?;
        for (shown, complete) in [(&full, true), (&undone, false)] {
            let (prior, _) = project_history(shown, &live, complete, false)?;
            assert_eq!(prior.as_ref(), &undone);
            let (recovered, draft_chars) = project_history(shown, &span, complete, true)?;
            assert_eq!(recovered, prior);
            assert_eq!(draft_chars, draft.chars().count());
            assert!(project_history(shown, &span, complete, false).is_err());
        }
        assert!(project_history(&shorter, &span, false, true).is_err());
        // An uninterrupted turn verifies the whole exchange against the older
        // history, rather than just the answer against the staged question.
        let older = scene(&format!("{title}\n\n{history}"));
        let exchange = super::format_exchange(question, answer);
        let verify = |expected| {
            read_revision_at(
                &path,
                owner,
                Some(&digest(&older)),
                Some(&native_text::read(&older)?),
                expected,
                false,
                2,
            )
        };
        assert!(verify(SavedText::Exact(&exchange)).is_err());
        assert_eq!(
            verify(SavedText::SubmittedReply(&exchange))?,
            Some((seal, projected))
        );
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
                "{title}\n{draft}\n{}",
                old_history.replace("A: 4", "A: 5")
            )),
        )?;
        assert!(
            readback().is_err(),
            "changed earlier answer must not settle"
        );

        fs::write(&path, &edited[..edited.len() - stroke.len()])?;
        assert!(readback().is_err(), "missing pen stroke must not settle");
        Ok(())
    })();
    let clean_file = fs::remove_file(path);
    let clean_directory = fs::remove_dir(directory);
    result
        .and(clean_file.map_err(Into::into))
        .and(clean_directory.map_err(Into::into))
}
