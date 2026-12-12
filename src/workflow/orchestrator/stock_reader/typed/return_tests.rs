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
        assert_eq!(readback()?, Some(digest(&saved)));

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
