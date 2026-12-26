use super::*;
use crate::device::stock_notebook::retained_operation;
use remarkable_open_sdk::native_adapter::ReaderFacts;

/// Walk only the local insertions for this source. An absent journal means the
/// next insertion is fresh. An unacknowledged journal can never be replayed.
pub(super) fn ordinary_predecessor(
    ledger: &Ledger,
    source: &ReaderFacts,
    mut confirms_deletion: impl FnMut(Uuid) -> Result<bool>,
) -> Result<Option<Uuid>> {
    let mut previous = None;
    let mut seen = std::collections::BTreeSet::new();
    while let Some(marker) = retained_operation(&ledger.store().paths.data, source, previous)? {
        let operation = marker.context("stock append has no recorded operation")?;
        let receipt = ledger.retained_stock_append(operation)?;
        let target = deleted_target(source, &receipt, &mut confirms_deletion)?;
        ensure!(seen.insert(target), "cycle in stock append history");
        previous = Some(target);
    }
    Ok(previous)
}

pub(super) fn deleted_target(
    source: &ReaderFacts,
    receipt: &BindingReceipt,
    confirms_deletion: impl FnOnce(Uuid) -> Result<bool>,
) -> Result<Uuid> {
    let document = Uuid::from_bytes(*source.page().document.as_bytes());
    let page = Uuid::from_bytes(*source.page().page.as_bytes());
    let target = receipt.observed_page;
    Ledger::validate_binding_receipt(receipt)?;
    ensure!(
        receipt.evidence_origin == PROCEDURE
            && receipt.acquisition == BindingAcquisition::Inserted
            && receipt.source.document == document
            && receipt.observed_document == document
            && receipt.source.page == page
            && !source
                .order()
                .iter()
                .any(|id| id.as_bytes() == target.as_bytes())
            && confirms_deletion(target)?,
        "deletion of the previously bound stock page is unconfirmed"
    );
    Ok(target)
}

#[cfg(test)]
#[test]
fn deleted_middle_conversation_requires_the_original_successor_to_be_preserved() -> Result<()> {
    use remarkable_open_sdk::{PageKey, Uuid as PageUuid};

    let mut receipt: BindingReceipt =
        serde_json::from_slice(include_bytes!("../../../../tests/fixtures/binding-v1.json"))?;
    receipt.evidence_origin = PROCEDURE.into();
    receipt.source.evidence_procedure = PROCEDURE.into();
    let sdk = |id: Uuid| PageUuid::parse(&id.to_string()).unwrap();
    let source = ReaderFacts::new(
        PageKey {
            document: sdk(receipt.source.document),
            page: sdk(receipt.source.page),
        },
        receipt.expected_order.iter().copied().map(sdk).collect(),
    )
    .map_err(|error| anyhow::anyhow!("invalid original order: {error:?}"))?;
    let target = receipt.observed_page;
    assert_eq!(
        deleted_target(&source, &receipt, |id| Ok(id == target))?,
        target
    );
    assert!(deleted_target(&source, &receipt, |_| Ok(false)).is_err());
    receipt.observed_order.swap(1, 2);
    assert!(deleted_target(&source, &receipt, |_| Ok(true)).is_err());
    Ok(())
}

#[cfg(test)]
#[test]
fn ordinary_stock_starts_separate_chats_after_confirmed_answer_page_deletion() -> Result<()> {
    use crate::{
        device::stock_notebook::fixture_dispatch_claim,
        storage::{Store, StorePaths},
        workflow::resident_output::StockAppendSource,
    };
    use remarkable_open_sdk::{PageKey, Uuid as PageUuid};
    use std::sync::Arc;

    let path = std::env::temp_dir().join(format!("stock-deleted-answer-{}", Uuid::new_v4()));
    let result = (|| {
        let store = Store::open(StorePaths {
            data: path.join("data"),
            cache: path.join("cache"),
            credentials: path.join("credentials"),
        })?;
        let ledger = Ledger::new(Arc::new(store));
        let mut receipt: BindingReceipt =
            serde_json::from_slice(include_bytes!("../../../../tests/fixtures/binding-v1.json"))?;
        receipt.evidence_origin = PROCEDURE.into();
        receipt.source.evidence_procedure = PROCEDURE.into();
        receipt.source.capability_revision = PROCEDURE.into();
        receipt.adapter_fingerprint = PROCEDURE.into();
        receipt.expected_order = vec![receipt.source.page];
        let sdk_id = |id: Uuid| PageUuid::parse(&id.to_string()).context("invalid fixture UUID");
        let page = PageKey {
            document: sdk_id(receipt.source.document)?,
            page: sdk_id(receipt.source.page)?,
        };
        let source = ReaderFacts::new(page, vec![page.page])
            .map_err(|err| anyhow::anyhow!("invalid fixture order: {err:?}"))?;
        let first_chat = receipt.conversation;
        let mut first_binding = None;
        let mut previous = None;
        let mut pages = vec![serde_json::json!({
            "id": receipt.source.page, "idx": {"value": "a"}, "template": {"value": "Blank"}
        })];
        let predecessor = |pages: &[serde_json::Value]| {
            let saved = serde_json::json!({
                "fileType": "notebook", "orientation": "portrait", "zoomMode": "bestFit",
                "cPages": {"pages": pages}
            });
            ordinary_predecessor(&ledger, &source, |id| {
                crate::device::native_page::page_marked_deleted(&saved, id)
            })
        };
        for question in ["First question", "Second question"] {
            assert_eq!(predecessor(&pages)?, previous);
            receipt.operation = fixture_dispatch_claim(
                &ledger.store().paths.data,
                StockAppendSource {
                    facts: &source,
                    after_deleted: previous,
                    operation: None,
                },
            )?;
            assert!(predecessor(&pages).is_err());
            receipt.observed_page = Uuid::new_v4();
            receipt.intended_target = Some(receipt.observed_page);
            receipt.observed_order = vec![receipt.source.page, receipt.observed_page];
            let binding_id = Ledger::binding_id(receipt.observed_document, receipt.observed_page);
            first_binding.get_or_insert(binding_id);
            ledger.create(receipt.conversation, Uuid::new_v4(), clock_ms()?)?;
            ledger.bind(
                receipt.operation,
                ledger.expected(Namespace::Conversation, receipt.conversation)?,
                ledger.expected(Namespace::Conversation, binding_id)?,
                receipt.clone(),
            )?;
            let user = turn(
                receipt.conversation,
                Uuid::new_v4(),
                Role::User,
                Outcome::Interpreted,
                Some(question.into()),
            )?;
            ledger.append(
                Uuid::new_v4(),
                ledger.expected(Namespace::Conversation, receipt.conversation)?,
                user,
                vec![],
            )?;
            assert!(
                predecessor(&pages).is_err(),
                "an absent page is not a confirmed deletion"
            );
            pages
                .push(serde_json::json!({"id": receipt.observed_page, "deleted": {"value": true}}));
            previous = Some(receipt.observed_page);
            assert_eq!(predecessor(&pages)?, previous);
            let old_text: Vec<_> = ledger
                .inspect(first_chat, false)?
                .into_iter()
                .filter_map(|r| match r {
                    Record::Turn(turn) => turn.text,
                    _ => None,
                })
                .collect();
            assert_eq!(old_text, ["First question"]);
            receipt.conversation = Uuid::new_v4();
        }
        ledger.delete(
            first_chat,
            Uuid::new_v4(),
            ledger.expected(Namespace::Conversation, first_chat)?,
            Some(ledger.expected(Namespace::Conversation, first_binding.unwrap())?),
        )?;
        assert_eq!(predecessor(&pages)?, previous);
        Ok(())
    })();
    std::fs::remove_dir_all(path)?;
    result
}
