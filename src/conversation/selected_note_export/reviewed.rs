use super::super::selected_reviewed_save::SelectedReviewedSave;
use super::*;

#[derive(Debug)]
pub(crate) struct ReviewedRegionUnclear;

impl std::fmt::Display for ReviewedRegionUnclear {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::writer::UNCLEAR_REVIEWED_REGION)
    }
}

pub(super) fn historical_footprint(
    projection: &SelectedDomainProjection,
    snapshot: &mut crate::storage::selection::SelectedSnapshot,
    reads: &mut SelectedReadBudget,
    source: &target::RegionSource,
    policy: &ReaderPreferences,
) -> Result<InstalledRegion> {
    let view = projection
        .target_views(&[source.export_target_use()])?
        .pop()
        .context("reviewed region target absent")?;
    let reference = ObjectRef {
        sha256: source.original.sha256.clone(),
        bytes: source.original.bytes,
    };
    let bytes = notebook::selected::read_selected_media(snapshot, &reference, reads)?;
    view.reviewed_region_footprint(source, &bytes, &mut || policy.require_result_time())
}

impl<'a> SelectedNoteExport<'a> {
    pub(crate) fn from_reviewed(
        reader: &'a SelectedAdmission,
        policy: &'a ReaderPreferences,
        binding: &SelectedBindingCandidate,
        submitted: &SelectedReviewedSave,
    ) -> Result<Self> {
        Self::prepare(
            reader,
            policy,
            binding,
            submitted.token().clone(),
            ExportPurpose::Reviewed(submitted),
        )
    }
}

fn displayed_page_correlation(
    projection: &SelectedDomainProjection,
    source: &WriterSource,
    binding: &BindingReceipt,
) -> Result<Uuid> {
    let Record::Turn(user) = projection
        .exact_reference(&projection.current_reference(Namespace::Conversation, source.turn)?)?
    else {
        bail!("Reviewed shared source has no original User");
    };
    ensure!(
        user.conversation == source.conversation
            && user.role == Role::User
            && user.sources.contains(&source.id),
        "Reviewed shared source ownership changed"
    );
    let id = crate::writer::stage(user.exchange, "fresh-capture");
    ensure!(
        user.sources.contains(&id),
        "Reviewed shared capture is not linked to the original User"
    );
    let capture =
        projection.exact_reference(&projection.current_reference(Namespace::Source, id)?)?;
    let page = match capture {
        Record::Source(image)
            if image.turn == user.id
                && image.conversation == source.conversation
                && image.purpose == "writer-saved-source" =>
        {
            let number = crate::conversation::selected_stock_page_number(
                &image.observation,
                binding,
                image
                    .stock_page_order
                    .as_deref()
                    .context("Reviewed shared stock order absent")?,
            )?;
            ensure!(
                source.selection == TextScope::Page { page: number },
                "Reviewed source page number differs"
            );
            image.observation.page
        }
        Record::ResidentCapture(image)
            if image.turn == user.id
                && image.conversation == source.conversation
                && image.before.document == source.document.document =>
        {
            ensure!(
                image.before.page == binding.source.page
                    && image.before.document == binding.source.document
                    && matches!(source.selection, TextScope::Page { page }
                        if page.checked_sub(1).is_some_and(|i|
                            image.before.order.get(i as usize) == Some(&image.before.page))),
                "Reviewed capture differs from the bound source page"
            );
            image.before.page
        }
        _ => bail!("Reviewed shared source has no exact physical page"),
    };
    Ok(crate::writer::page_note(source.document.document, page))
}

pub(super) fn scope(
    projection: &SelectedDomainProjection,
    source: &WriterSource,
    binding: &BindingReceipt,
) -> Result<SelectedNoteScope> {
    if source.region.is_some() {
        return Ok(SelectedNoteScope::Region { separate: false });
    }
    // A transcribed page and a visual page share the same original capture.
    // A transcript-only draft has no capture and keeps its own note identity.
    let captured_page = matches!(source.selection, TextScope::Page { .. })
        && matches!(projection.head(Namespace::Conversation, source.turn),
            Some((_, Some(Record::Turn(user))))
                if user.sources.contains(&crate::writer::stage(user.exchange, "fresh-capture")));
    let id = if captured_page
        || source
            .document
            .extractor_revision
            .starts_with(crate::retrieval::notebook::WRITER_DISPLAYED_VISUAL_REVISION)
    {
        displayed_page_correlation(projection, source, binding)?
    } else {
        crate::writer::stage(source.id, "reviewed-draft-note")
    };
    Ok(SelectedNoteScope::Page(id))
}
