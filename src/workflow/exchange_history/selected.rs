use super::*;
use crate::{
    conversation::{
        Mode, Record, SelectedAdmission, INSTALLED_FIRST_COMPOSER_READBACK,
        INSTALLED_FIRST_READER_READBACK, INSTALLED_REUSED_READBACK,
    },
    storage::selection::SelectionToken,
};

/// Read the exact completed exchange from the current selected winner. The
/// caller must hold selected effect authority when using this projection to edit.
pub(crate) fn project_selected(
    reader: &SelectedAdmission,
    token: &SelectionToken,
    conversation: Uuid,
    owner: &PageOwner,
    composer: &str,
    observation: &SourceObservation,
) -> Result<(Projection, Uuid, String)> {
    ensure!(
        owner.matches_source(observation)
            && !owner.session.is_empty()
            && !owner.visit.is_empty()
            && observation
                .content_revision
                .as_deref()
                .is_some_and(crate::storage::valid_digest)
            && matches!(
                observation.evidence_procedure.as_str(),
                INSTALLED_FIRST_READER_READBACK
                    | INSTALLED_FIRST_COMPOSER_READBACK
                    | INSTALLED_REUSED_READBACK
            ),
        "Selected history requires the original installed answer save"
    );
    let actor = reader.writer_store().actor_id;
    let (context, selected, binding) = reader.installed_presentation(
        token,
        conversation,
        observation,
        &presentation_budget(),
        presentation_size,
    )?;
    ensure!(
        binding.binding_actor() == actor
            && binding.receipt().evidence_origin == "installed-native-guarded-v1",
        "Selected presentation binding is not locally owned"
    );
    let selected_turn = |id: Uuid| {
        let (head, Some(Record::Turn(turn))) = selected
            .head(Namespace::Conversation, id)
            .context("Selected presentation turn unavailable")?
        else {
            anyhow::bail!("Selected presentation turn unavailable");
        };
        Ok((head, turn))
    };
    let (exchanges, latest_complete) =
        plan_projection(conversation, owner, composer, &context, |turn| {
            let (head, current) = selected_turn(turn.id)?;
            ensure!(current == turn, "Selected presentation turn changed");
            presented_turn(turn, head.revision_id)
        })?;
    ensure!(
        latest_complete,
        "Selected presentation has no completed exchange"
    );
    let pair = exchanges
        .first()
        .context("Selected presentation exchange missing")?;
    let [question, answer] = pair.turns.as_slice() else {
        anyhow::bail!("Selected presentation exchange incomplete");
    };
    let (user_head, _) = selected_turn(question.id)?;
    let (answer_head, assistant) = selected_turn(answer.id)?;
    let completion = assistant
        .completion
        .as_ref()
        .context("Selected answer save unconfirmed")?;
    ensure!(
        user_head.actor_id == actor
            && answer_head.actor_id == actor
            && assistant.mode == Mode::Reader
            && completion.observation == *observation
            && completion.procedure == observation.evidence_procedure
            && completion.exact_text == answer.text
            && !completion.native_operation.is_nil(),
        "Selected answer does not match the local presentation"
    );

    let body = if question.id != crate::writer::stage(pair.id, "composer-user") {
        let used = selected.head(
            Namespace::Conversation,
            crate::conversation::target::TargetUse::id(question.id),
        );
        match used {
            Some((_, Some(Record::TargetUse(used)))) => Ledger::verified_installed_answer_body(
                used,
                conversation,
                question.id,
                &answer.text,
            )?,
            Some(_) => anyhow::bail!("Invalid selected answer source record"),
            None => &answer.text,
        }
    } else {
        &answer.text
    }
    .to_owned();
    Ok((
        Projection {
            root: binding.root_revision(),
            binding: binding.binding_revision(),
            exchanges,
            latest_complete,
        },
        completion.native_operation,
        body,
    ))
}
