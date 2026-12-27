include!("development_pre_enter_guard.rs");

use anyhow::Result;
use clap::Parser;
use dotenv::dotenv;
use log::info;
use remarkable_reader_buddy::config::{self, Config, Environment, Overrides};
use remarkable_reader_buddy::storage::{files, sync::Worker};
use remarkable_reader_buddy::{OpenAI, Orchestrator, Workflow};
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

/// Existing ordinary stdin maintenance and selected history-file commands share
/// their historical flag. Dispatch by operation and explicit input transport;
/// decoding failures never fall through to another operation family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum ConversationOperation {
    Inspect,
    Prepare,
    Apply,
    Status,
    Context,
    RecoverPending,
    WriterInspect,
    WriterGenerate,
    WriterGenerateImage,
    WriterGenerateTarget,
    WriterRefine,
    WriterRecover,
    TargetChange,
}
impl ConversationOperation {
    fn selected(
        self,
        input: &std::path::Path,
    ) -> Option<remarkable_reader_buddy::reader_runtime::Operation> {
        use remarkable_reader_buddy::reader_runtime::Operation;
        match self {
            Self::Inspect if input != std::path::Path::new("-") => Some(Operation::Inspect),
            Self::Context => Some(Operation::Context),
            Self::RecoverPending => Some(Operation::RecoverPending),
            _ => None,
        }
    }
    fn ordinary(self) -> Option<remarkable_reader_buddy::conversation_maintenance::Operation> {
        use remarkable_reader_buddy::conversation_maintenance::Operation;
        match self {
            Self::Inspect => Some(Operation::Inspect),
            Self::Prepare => Some(Operation::Prepare),
            Self::Apply => Some(Operation::Apply),
            Self::Status => Some(Operation::Status),
            _ => None,
        }
    }
}

#[derive(Parser)]
#[command(author, version = env!("READER_BUDDY_VERSION"))]
#[command(
    about = "Buddy for reMarkable tablets. Reader answers questions about marked content. Writer drafts and refines notes."
)]
pub struct Args {
    /// Explicit one-shot disposable native Reader output; development build only.
    #[cfg(all(
        target_os = "linux",
        feature = "development-resident-bootstrap",
        feature = "development-input-diagnostics",
        not(feature = "installed-resident-output")
    ))]
    #[arg(long, exclusive = true)]
    development_resident_output_plan: Option<std::path::PathBuf>,

    /// Existing-only generation-inclusive accounting; no runtime activation
    #[arg(long, exclusive = true)]
    inspect_owned_data_v3: bool,
    /// Count validated historical local selected-outbox records
    #[arg(long, exclusive = true)]
    inspect_selected_outbox: bool,
    /// Emit the embedded canonical-object schema without reading saved configuration
    #[arg(long, exclusive = true)]
    configuration_schema: bool,
    /// Export explicit private portable preferences; no runtime/configuration changes
    #[arg(long, exclusive = true, value_name = "CONFIG_FILE")]
    export_portable_configuration: Option<std::path::PathBuf>,
    /// Validate an explicit portable preference artifact without exposing its text
    #[arg(long, exclusive = true, value_name = "ARTIFACT_FILE")]
    inspect_portable_configuration: Option<std::path::PathBuf>,
    /// Private conditional import of explicit portable preference declarations
    #[arg(long,value_enum,conflicts_with_all=["product_settings_operation","product_settings_input","research_settings_operation","research_settings_input","inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","writer_note"])]
    portable_configuration_operation: Option<config::portable::import::Operation>,
    /// Exact-dash private JSON stdin only; no input-file fallback
    #[arg(
        long,
        value_name = "INPUT",
        requires = "portable_configuration_operation",
        conflicts_with_all=["product_settings_operation","product_settings_input","research_settings_operation","research_settings_input","inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","writer_note"]
    )]
    portable_configuration_input: Option<std::path::PathBuf>,
    /// Fixed installed stock recovery; never starts ordinary application services
    #[arg(long, exclusive = true)]
    resident_stock_recovery: bool,
    /// RM1 saved-page observation only. Zero checks an idle snapshot, 1..60 waits for a Reader release.
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[arg(long, exclusive = true, value_name = "SECONDS", value_parser = clap::value_parser!(u8).range(0..=60))]
    rm1_preflight: Option<u8>,
    /// Verify idle RM1 page buttons and both portrait SDK plans without turning a page.
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[arg(long, exclusive = true)]
    rm1_inspect_buttons: bool,
    /// Inspect the existing RM1 editor and sync services without loading or starting either.
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[arg(long, exclusive = true)]
    rm1_inspect_services: bool,
    /// Installed stock notebook Reader for reMarkable 2 firmware 3.29.2.1.
    #[arg(long, exclusive = true)]
    stock_notebook_reader: bool,
    /// Explicit offline confirmed handwriting records; strict bounded JSON stdin
    #[arg(long, exclusive = true)]
    handwriting: bool,
    /// Explicit unverified page transcription with selected confirmed examples
    #[arg(long, exclusive = true)]
    handwriting_transcription: bool,
    /// Saved role and export-backend declarations; no runtime activation
    #[arg(long, value_enum, conflicts_with_all = ["resident_stock_recovery", "handwriting", "research_settings_operation", "research_settings_input", "inspect_conversations", "conversation_operation", "conversation_input", "inspect_source_cache", "source_cache_operation", "source_cache_input", "credential_reference_operation", "credential_reference_input", "model_credential_operation", "model_credential_input", "memory_settings_operation", "memory_settings_input", "ordinary_export_operation", "ordinary_export_input", "model_settings_operation", "model_settings_input", "restore_operation", "restore_input", "basic_settings_operation", "basic_settings_input", "configuration_operation", "simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note", "writer_note"])]
    product_settings_operation: Option<config::product_settings::Operation>,
    #[arg(long, value_name = "INPUT", requires = "product_settings_operation", conflicts_with_all = ["resident_stock_recovery", "handwriting", "research_settings_operation", "research_settings_input", "inspect_conversations", "conversation_operation", "conversation_input", "inspect_source_cache", "source_cache_operation", "source_cache_input", "credential_reference_operation", "credential_reference_input", "model_credential_operation", "model_credential_input", "memory_settings_operation", "memory_settings_input", "ordinary_export_operation", "ordinary_export_input", "model_settings_operation", "model_settings_input", "restore_operation", "restore_input", "basic_settings_operation", "basic_settings_input", "configuration_operation", "simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note", "writer_note"])]
    product_settings_input: Option<std::path::PathBuf>,
    /// Deliberate saved research policy; no runtime/provider activation
    #[arg(long, value_enum, conflicts_with_all = ["inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note"])]
    research_settings_operation: Option<config::research_settings::Operation>,
    #[arg(long, requires = "research_settings_operation", conflicts_with_all = ["inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note"])]
    research_settings_input: Option<std::path::PathBuf>,

    /// Linux-only ordinary root candidates; requires a fresh separate cleanup preview
    #[arg(long,conflicts_with_all=["conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input","model_credential_operation","model_credential_input","credential_reference_operation","credential_reference_input"])]
    inspect_conversations: bool,
    /// Filter the ordinary inventory to confirmed deleted Buddy notebook pages
    #[arg(long, requires = "inspect_conversations", conflicts_with_all = [
        "configuration_schema", "inspect_owned_data_v3", "inspect_selected_outbox",
        "research_settings_input"
    ])]
    deleted_pages: bool,
    /// Deliberate Linux-only logical deletion of one ordinary historical conversation
    #[arg(long,value_enum,requires="conversation_input",conflicts_with_all=["inspect_source_cache","source_cache_operation","source_cache_input","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input","model_credential_operation","model_credential_input","credential_reference_operation","credential_reference_input"])]
    conversation_operation: Option<ConversationOperation>,
    /// Exact-dash JSON for ordinary maintenance; bounded file JSON for selected history
    #[arg(long, value_name = "INPUT", requires = "conversation_operation")]
    conversation_input: Option<std::path::PathBuf>,

    /// Linux-only metadata candidates; no payload reads or cleanup authority
    #[arg(long, conflicts_with_all=["source_cache_operation","source_cache_input","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input","model_credential_operation","model_credential_input","credential_reference_operation","credential_reference_input"])]
    inspect_source_cache: bool,
    /// Linux-only prepared deletion of one owned derived source-cache slot
    #[arg(long, value_enum, requires="source_cache_input", conflicts_with_all=["simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input","model_credential_operation","model_credential_input","credential_reference_operation","credential_reference_input"])]
    source_cache_operation: Option<remarkable_reader_buddy::source_cache_maintenance::Operation>,
    #[arg(long, value_name = "INPUT", requires = "source_cache_operation")]
    source_cache_input: Option<std::path::PathBuf>,
    /// Private saved credential reference only; no credential-file or runtime activation
    #[arg(long,value_enum,conflicts_with_all=["simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input","model_credential_operation","model_credential_input"])]
    credential_reference_operation: Option<config::credential_reference::Operation>,
    #[arg(
        long,
        value_name = "INPUT",
        requires = "credential_reference_operation"
    )]
    credential_reference_input: Option<std::path::PathBuf>,
    /// Linux-only private Capacities OAuth exchange, status or resume through bounded JSON stdin
    #[cfg(target_os = "linux")]
    #[arg(long, exclusive = true)]
    capacities_oauth: bool,
    /// Protected declared credential only; confidential transport, no provider activation
    #[arg(long,value_enum,conflicts_with_all=["simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input","memory_settings_operation","memory_settings_input"])]
    model_credential_operation: Option<config::model_credential::Operation>,
    #[arg(long, value_name = "INPUT", requires = "model_credential_operation")]
    model_credential_input: Option<std::path::PathBuf>,
    /// Saved memory declarations only; no profile creation or runtime activation
    #[arg(long,value_enum,conflicts_with_all=["simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input","ordinary_export_operation","ordinary_export_input"])]
    memory_settings_operation: Option<config::memory_settings::Operation>,
    #[arg(long, value_name = "INPUT", requires = "memory_settings_operation")]
    memory_settings_input: Option<std::path::PathBuf>,
    /// Original-bound ordinary format1 export; no runtime or selected activation
    #[arg(long,value_enum,requires="ordinary_export_input",conflicts_with_all=["simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","configuration_operation","basic_settings_operation","basic_settings_input","restore_operation","restore_input","model_settings_operation","model_settings_input"])]
    ordinary_export_operation:
        Option<remarkable_reader_buddy::ordinary_export_maintenance::Operation>,
    #[arg(long, value_name = "INPUT", requires = "ordinary_export_operation")]
    ordinary_export_input: Option<std::path::PathBuf>,
    /// Private saved model/endpoint editing; never provider/runtime activation
    #[arg(long, value_enum, conflicts_with_all = ["simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note", "configuration_operation", "basic_settings_operation", "basic_settings_input", "restore_operation", "restore_input"])]
    model_settings_operation: Option<config::model_settings::Operation>,
    #[arg(long, value_name = "INPUT", requires = "model_settings_operation")]
    model_settings_input: Option<std::path::PathBuf>,
    /// Conditional ordinary owned restore; never selected/device/runtime activation
    #[arg(long, value_enum, requires = "restore_input", conflicts_with_all = ["simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note", "configuration_operation", "basic_settings_operation", "basic_settings_input"])]
    restore_operation: Option<remarkable_reader_buddy::restore_maintenance::Operation>,
    /// Exact-dash bounded JSON stdin; no file fallback
    #[arg(long, value_name = "INPUT", requires = "restore_operation")]
    restore_input: Option<std::path::PathBuf>,
    /// Deliberate three-field saved settings maintenance; never runtime activation
    #[arg(long, value_enum, conflicts_with_all = ["simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note", "configuration_operation"])]
    basic_settings_operation: Option<config::basic::Operation>,
    /// Exact-dash bounded JSON stdin for prepare/apply/status; never a file fallback
    #[arg(long, value_name = "INPUT", requires = "basic_settings_operation")]
    basic_settings_input: Option<std::path::PathBuf>,
    /// Inspect saved declarations or explicitly create the first configuration without starting the runtime
    #[arg(long, value_enum, conflicts_with_all = ["simulate", "inspect_owned_data", "api_key", "model", "base_url", "trigger_corner", "log_level", "debug_dump", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input", "archive_operation", "archive_input", "personalization_operation", "export_note"])]
    configuration_operation: Option<config::inspection::CliOperation>,
    /// Run a bounded local scenario (offline unless explicitly live)
    #[arg(long, value_name = "SCENARIO", conflicts_with_all = ["api_key", "model", "base_url", "trigger_corner", "debug_dump"])]
    simulate: Option<std::path::PathBuf>,
    /// Report existing Buddy-owned file sizes without starting the Reader
    #[arg(long, conflicts_with_all = ["simulate", "api_key", "model", "base_url", "trigger_corner", "debug_dump", "export_note", "personalization_operation"])]
    inspect_owned_data: bool,
    /// API key (prefer OPENAI_API_KEY to avoid shell history/process-list exposure)
    #[arg(long)]
    api_key: Option<String>,
    /// OpenAI model to use
    #[arg(long, short)]
    model: Option<String>,
    /// OpenAI endpoint (overrides OPENAI_BASE_URL)
    #[arg(long)]
    base_url: Option<String>,
    /// Trigger corner (UR, UL, LR, LL). Defaults to lower-right unless set in the config file.
    #[arg(long)]
    trigger_corner: Option<String>,
    /// Global log level, overriding RUST_LOG: off, error, warn, info, debug, trace
    #[arg(long)]
    log_level: Option<log::LevelFilter>,
    /// Save local page-image diagnostics (independent of logging)
    #[arg(long)]
    debug_dump: bool,
    /// One-shot local memory maintenance; no provider or tablet runtime
    #[arg(long, value_enum, requires = "memory_input", conflicts_with_all = ["simulate", "api_key", "model", "base_url", "trigger_corner", "debug_dump", "log_level", "inspect_owned_data", "export_note", "personalization_operation"])]
    memory_operation: Option<remarkable_reader_buddy::memory::maintenance::Operation>,
    /// Bounded JSON input for an explicit memory operation
    #[arg(long, value_name = "FILE", requires = "memory_operation")]
    memory_input: Option<std::path::PathBuf>,
    /// Explicit storage-mode maintenance or qualified provider control; no runtime activation
    #[arg(long, value_enum, conflicts_with_all = ["simulate", "api_key", "model", "base_url", "trigger_corner", "debug_dump", "log_level", "inspect_owned_data", "export_note", "personalization_operation", "memory_operation", "memory_input"])]
    sync_mode_operation: Option<remarkable_reader_buddy::mode_maintenance::Operation>,
    /// Bounded choice JSON; provider controls require exact-dash stdin
    #[arg(
        long,
        value_name = "FILE",
        requires = "sync_mode_operation",
        required_if_eq("sync_mode_operation", "choose")
    )]
    sync_mode_input: Option<std::path::PathBuf>,
    /// Explicit offline archive inspection or selected-history export
    #[arg(long, value_enum, requires = "archive_input", conflicts_with_all = ["simulate", "api_key", "model", "base_url", "trigger_corner", "debug_dump", "log_level", "inspect_owned_data", "export_note", "personalization_operation", "memory_operation", "memory_input", "sync_mode_operation", "sync_mode_input"])]
    archive_operation: Option<remarkable_reader_buddy::archive_maintenance::Operation>,
    /// Strict bounded path JSON from an absolute file or exact-dash stdin
    #[arg(long, value_name = "FILE", requires = "archive_operation")]
    archive_input: Option<std::path::PathBuf>,
    /// Fixed local personalization maintenance; mutation JSON comes from bounded stdin
    #[arg(long, value_enum, conflicts_with_all=["simulate","api_key","model","base_url","trigger_corner","debug_dump","log_level","export_note"])]
    personalization_operation: Option<config::personalization::Operation>,
    /// Export prepared Markdown or reconcile a prior export; bounded JSON stdin
    #[arg(long, conflicts_with_all=["simulate","api_key","model","base_url","trigger_corner","debug_dump","log_level","personalization_operation"])]
    export_note: bool,
    /// Generate/refine an unrendered Writer draft or prepare export; bounded JSON stdin
    #[arg(long, conflicts_with_all=["research_settings_operation","research_settings_input","inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note"])]
    writer_note: bool,
    /// Inspect, explicitly edit, or observe an original shared preference operation
    #[arg(long, value_enum, requires="shared_preferences_input", conflicts_with_all=["inspect_owned_data_v3","inspect_selected_outbox","configuration_schema","export_portable_configuration","inspect_portable_configuration","portable_configuration_operation","portable_configuration_input","resident_stock_recovery","handwriting","product_settings_operation","product_settings_input","research_settings_operation","research_settings_input","inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","writer_note"])]
    shared_preferences_operation: Option<remarkable_reader_buddy::shared_preferences::Operation>,
    #[arg(long, requires="shared_preferences_operation", conflicts_with_all=["inspect_owned_data_v3","inspect_selected_outbox","configuration_schema","export_portable_configuration","inspect_portable_configuration","portable_configuration_operation","portable_configuration_input","resident_stock_recovery","handwriting","product_settings_operation","product_settings_input","research_settings_operation","research_settings_input","inspect_conversations","conversation_operation","conversation_input","inspect_source_cache","source_cache_operation","source_cache_input","credential_reference_operation","credential_reference_input","model_credential_operation","model_credential_input","memory_settings_operation","memory_settings_input","ordinary_export_operation","ordinary_export_input","model_settings_operation","model_settings_input","restore_operation","restore_input","basic_settings_operation","basic_settings_input","configuration_operation","simulate","inspect_owned_data","api_key","model","base_url","trigger_corner","log_level","debug_dump","memory_operation","memory_input","sync_mode_operation","sync_mode_input","archive_operation","archive_input","personalization_operation","export_note","writer_note"])]
    shared_preferences_input: Option<std::path::PathBuf>,
}

fn logging(level: Option<log::LevelFilter>, environment: Option<&str>) -> env_logger::Builder {
    let mut builder = env_logger::Builder::new();
    if let Some(level) = level {
        builder.filter_level(level);
    } else if let Some(filter) = environment {
        builder.parse_filters(filter);
    } else {
        builder
            .filter_level(log::LevelFilter::Info)
            .filter_module("reader_buddy", log::LevelFilter::Debug)
            .filter_module("remarkable_reader_buddy", log::LevelFilter::Debug);
    }
    builder.format_timestamp_millis();
    builder
}

// The development observers discard all source errors. Do not let main's
// Debug formatter append a backtrace to their fixed refusal messages.
#[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
fn report_rm1(result: Result<&'static str>) {
    match result {
        Ok(report) => println!("{report}"),
        Err(reason) => {
            eprintln!("Error: {reason}");
            std::process::exit(1);
        }
    }
}

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(result) = remarkable_reader_buddy::retrieval::pdf_worker::dispatch() {
        return result;
    }

    let args = Args::parse();
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    if args.rm1_inspect_buttons {
        report_rm1(remarkable_reader_buddy::device::rm1_preflight::inspect_buttons());
        return Ok(());
    }
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    if args.rm1_inspect_services {
        use remarkable_reader_buddy::workflow::resident_supervisor::service::vendor::rm1;
        report_rm1(rm1::inspect());
        return Ok(());
    }
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    if let Some(seconds) = args.rm1_preflight {
        report_rm1(remarkable_reader_buddy::device::rm1_preflight::observe(
            seconds,
        ));
        return Ok(());
    }
    if let Some(operation) = args.shared_preferences_operation {
        let report = remarkable_reader_buddy::shared_preferences::run(
            operation,
            args.shared_preferences_input
                .as_deref()
                .expect("required preference input"),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if args.capacities_oauth {
        return config::capacities::command::run_cli(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdout().lock(),
        );
    }
    if let Some(operation) = args.portable_configuration_operation {
        use config::portable::import;
        let path = std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into);
        let report = if operation == import::Operation::Inspect {
            if args.portable_configuration_input.is_some() {
                import::invalid_input(operation)
            } else {
                import::inspect(path)
            }
        } else if args
            .portable_configuration_input
            .as_ref()
            .is_some_and(|p| p.as_os_str() == std::ffi::OsStr::new("-"))
        {
            import::run_stdin(operation, path, &mut std::io::stdin().lock())
        } else {
            import::unsupported_input(operation)
        };
        return report.write_to(&mut std::io::stdout().lock());
    }
    if let Some(path) = args.export_portable_configuration {
        return config::portable::export(path).write_to(&mut std::io::stdout().lock());
    }
    if let Some(path) = args.inspect_portable_configuration {
        return config::portable::inspect(path).write_to(&mut std::io::stdout().lock());
    }
    if args.inspect_selected_outbox {
        return remarkable_reader_buddy::outbox_status::run(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
        )
        .write_to(&mut std::io::stdout().lock());
    }
    if args.configuration_schema {
        return config::schema::write_to(&mut std::io::stdout().lock());
    }
    if args.resident_stock_recovery {
        return stock_recovery();
    }
    if args.handwriting_transcription {
        let report = remarkable_reader_buddy::handwriting_transcription::command::dispatch(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        let succeeded = report
            .write_to(&mut std::io::stdout().lock())
            .map_err(|_| anyhow::anyhow!("output-failure"))?;
        anyhow::ensure!(succeeded, "transcription-refused");
        return Ok(());
    }
    if args.handwriting {
        let report = remarkable_reader_buddy::handwriting::command::run(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report
            .write_to(&mut std::io::stdout().lock())
            .map_err(|_| anyhow::anyhow!("output-failure"))?;
        return Ok(());
    }
    if args.writer_note {
        let report = remarkable_reader_buddy::writer::command::dispatch(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        serde_json::to_writer(std::io::stdout().lock(), &report)?;
        println!();
        return Ok(());
    }
    if let Some(operation) = args.research_settings_operation {
        let report = if operation == config::research_settings::Operation::Inspect {
            if args.research_settings_input.is_some() {
                config::research_settings::invalid_input(operation)
            } else {
                config::research_settings::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .research_settings_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::research_settings::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::research_settings::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }

    if args.inspect_conversations {
        use remarkable_reader_buddy::conversation_maintenance;
        let config = std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into);
        let report = if args.deleted_pages {
            conversation_maintenance::inspect_deleted_pages(config)
        } else {
            conversation_maintenance::inspect_inventory(config)
        };
        return report.write_to(&mut std::io::stdout().lock());
    }
    if let Some(operation) = args.conversation_operation {
        let input = args.conversation_input.as_deref().expect("required input");
        if matches!(operation, ConversationOperation::TargetChange) {
            return remarkable_reader_buddy::conversation::target_command::run(
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                input,
                &mut std::io::stdin().lock(),
            )
            .write_to(&mut std::io::stdout().lock());
        }
        use remarkable_reader_buddy::writer::selected_command as selected_writer;
        let writer_operation = match operation {
            ConversationOperation::WriterInspect => Some(selected_writer::Operation::Inspect),
            ConversationOperation::WriterGenerate => Some(selected_writer::Operation::Generate),
            ConversationOperation::WriterGenerateImage => {
                Some(selected_writer::Operation::GenerateImage)
            }
            ConversationOperation::WriterGenerateTarget => {
                Some(selected_writer::Operation::GenerateTarget)
            }
            ConversationOperation::WriterRefine => Some(selected_writer::Operation::Refine),
            ConversationOperation::WriterRecover => Some(selected_writer::Operation::Recover),
            _ => None,
        };
        if let Some(operation) = writer_operation {
            return selected_writer::run(
                operation,
                input,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
            .write_to(&mut std::io::stdout().lock());
        }
        if let Some(selected) = operation.selected(input) {
            let mut report = remarkable_reader_buddy::reader_runtime::run(
                selected,
                input,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            );
            report.write_to(&mut std::io::stdout().lock())?;
            return Ok(());
        }
        return remarkable_reader_buddy::conversation_maintenance::run(
            operation.ordinary().expect("ordinary operation family"),
            input,
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        )
        .write_to(&mut std::io::stdout().lock());
    }
    if args.inspect_source_cache {
        return remarkable_reader_buddy::source_cache_inventory::run(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
        )
        .write_to(&mut std::io::stdout().lock());
    }
    if let Some(operation) = args.source_cache_operation {
        return remarkable_reader_buddy::source_cache_maintenance::run(
            operation,
            args.source_cache_input.as_deref().expect("required input"),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        )
        .write_to(&mut std::io::stdout().lock());
    }
    if let Some(operation) = args.credential_reference_operation {
        let report = if operation == config::credential_reference::Operation::Inspect {
            if args.credential_reference_input.is_some() {
                config::credential_reference::invalid_input(operation)
            } else {
                config::credential_reference::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .credential_reference_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::credential_reference::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::credential_reference::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.model_credential_operation {
        let report = if operation == config::model_credential::Operation::Inspect {
            if args.model_credential_input.is_some() {
                config::model_credential::invalid_input(operation)
            } else {
                config::model_credential::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args.model_credential_input.as_deref() == Some(std::path::Path::new("-")) {
            config::model_credential::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::model_credential::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.memory_settings_operation {
        let report = if operation == config::memory_settings::Operation::Inspect {
            if args.memory_settings_input.is_some() {
                config::memory_settings::invalid_input(operation)
            } else {
                config::memory_settings::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .memory_settings_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::memory_settings::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::memory_settings::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.ordinary_export_operation {
        let report = remarkable_reader_buddy::ordinary_export_maintenance::run(
            operation,
            args.ordinary_export_input
                .as_deref()
                .expect("required export input"),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.model_settings_operation {
        let report = if operation == config::model_settings::Operation::Inspect {
            if args.model_settings_input.is_some() {
                config::model_settings::invalid_input(operation)
            } else {
                config::model_settings::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .model_settings_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::model_settings::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::model_settings::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.restore_operation {
        let report = remarkable_reader_buddy::restore_maintenance::run(
            operation,
            args.restore_input
                .as_deref()
                .expect("required restore input"),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.product_settings_operation {
        let report = if operation == config::product_settings::Operation::Inspect {
            if args.product_settings_input.is_some() {
                config::product_settings::invalid_input(operation)
            } else {
                config::product_settings::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .product_settings_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::product_settings::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::product_settings::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.basic_settings_operation {
        let report = if operation == config::basic::Operation::Inspect {
            if args.basic_settings_input.is_some() {
                config::basic::invalid_input(operation)
            } else {
                config::basic::inspect(
                    std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                )
            }
        } else if args
            .basic_settings_input
            .as_ref()
            .is_some_and(|input| input.as_os_str() == std::ffi::OsStr::new("-"))
        {
            config::basic::run_stdin(
                operation,
                std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
                &mut std::io::stdin().lock(),
            )
        } else {
            config::basic::unsupported_input(operation)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.configuration_operation {
        config::inspection::write_cli(
            operation,
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdout().lock(),
        )?;
        return Ok(());
    }
    if let Some(operation) = args.archive_operation {
        let report = remarkable_reader_buddy::archive_maintenance::run_cli(
            operation,
            args.archive_input
                .as_deref()
                .expect("required archive input"),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if let Some(operation) = args.sync_mode_operation {
        remarkable_reader_buddy::mode_maintenance::write_cli(
            operation,
            args.sync_mode_input.as_deref(),
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
        )?;
        return Ok(());
    }
    if let Some(operation) = args.memory_operation {
        let input = args
            .memory_input
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("memory input absent"))?;
        let config_path = std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into);
        let report = if input.as_os_str() == std::ffi::OsStr::new("-") {
            remarkable_reader_buddy::memory::maintenance::run_stdin(
                operation,
                &mut std::io::stdin().lock(),
                config_path,
            )
        } else {
            remarkable_reader_buddy::memory::maintenance::run(operation, input, config_path)
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if args.inspect_owned_data_v3 {
        let report = match Config::load(std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into)) {
            Ok(config) => remarkable_reader_buddy::storage::inspection_v3::inspect_owned_data(&config.paths),
            Err(_) => remarkable_reader_buddy::storage::inspection_v3::Inspection::configuration_unavailable(),
        };
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    if args.inspect_owned_data {
        let report = match Config::load(std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into)) {
            Ok(config) => remarkable_reader_buddy::storage::inspection::inspect_owned_data(&config.paths),
            Err(_) => remarkable_reader_buddy::storage::inspection::OwnedDataReport::configuration_unavailable(),
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.export_note {
        let report = remarkable_reader_buddy::note_export::command::run(
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        serde_json::to_writer(std::io::stdout().lock(), &report)?;
        println!();
        return Ok(());
    }
    if let Some(operation) = args.personalization_operation {
        let report = config::personalization::run_command(
            operation,
            std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into),
            &mut std::io::stdin().lock(),
        );
        report.write_to(&mut std::io::stdout().lock())?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    remarkable_reader_buddy::workflow::resident_supervisor::recovery::refuse_occupied_activation()?;
    #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
    anyhow::ensure!(
        !args.stock_notebook_reader,
        "This build has no installed stock notebook Reader"
    );
    #[cfg(target_os = "linux")]
    if args.simulate.is_none() && !args.stock_notebook_reader {
        if let Some(path) = std::env::var_os("REMARKABLE_BUDDIES_CONFIG") {
            if remarkable_reader_buddy::reader_runtime::run_installed_selected(path.into(), || {
                logging(args.log_level, std::env::var("RUST_LOG").ok().as_deref()).init();
            })? {
                return Ok(());
            }
        }
    }
    #[cfg(target_os = "linux")]
    let notification_environment = if args.simulate.is_none() {
        Some(remarkable_reader_buddy::workflow::resident_supervisor::health::NotificationEnvironment::capture())
    } else {
        None
    };
    dotenv().ok();
    if let Some(path) = args.simulate {
        logging(args.log_level, std::env::var("RUST_LOG").ok().as_deref()).init();
        remarkable_reader_buddy::simulator::run_any_file(&path)?;
        return Ok(());
    }
    let config = Config::load(std::env::var_os("REMARKABLE_BUDDIES_CONFIG").map(Into::into))?;
    use remarkable_reader_buddy::workflow::conversation_dispatch::{Dispatch, RuntimeRoute};
    let route = RuntimeRoute::for_config(&config);
    anyhow::ensure!(
        route.admits_startup(&config),
        "Reader is disabled in saved settings and no Writer route is available"
    );
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    if args.stock_notebook_reader && config.reader.selection.is_some() {
        return remarkable_reader_buddy::reader_runtime::run_installed_selected_stock(
            config,
            notification_environment,
            || {
                let mut logger = logging(args.log_level, std::env::var("RUST_LOG").ok().as_deref());
                logger
                    .filter_module("ureq", log::LevelFilter::Off)
                    .filter_module("ureq_proto", log::LevelFilter::Off)
                    .init();
            },
        );
    }
    if config.reader_enabled() && config.reader.selection.is_none() {
        remarkable_reader_buddy::memory::context::admit_ordinary(&config.memory)?;
    }
    let admitted_store = match remarkable_reader_buddy::reader_runtime::startup(&config) {
        remarkable_reader_buddy::reader_runtime::StartupDecision::Ordinary(store) => store,
        remarkable_reader_buddy::reader_runtime::StartupDecision::Report(mut report) => {
            if config.reader.selection.is_none() {
                return Err(report.into_ordinary_startup_error());
            }
            report.write_to(&mut std::io::stdout().lock())?;
            return Ok(());
        }
    };
    #[cfg(target_os = "linux")]
    let resident_selection = if args.stock_notebook_reader {
        None
    } else {
        remarkable_reader_buddy::workflow::resident_supervisor::recovery::activation::InstalledReaderSelection::load(
            std::time::Instant::now() + Duration::from_secs(10),
        )?
    };
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    let installed_writer = args.stock_notebook_reader
        || resident_selection
            .as_ref()
            .is_some_and(|selection| selection.has_installed_output());
    #[cfg(not(all(target_os = "linux", feature = "installed-resident-output")))]
    let installed_writer = false;
    anyhow::ensure!(
        config.reader_enabled() || installed_writer,
        "Reader is disabled in saved settings and installed Writer input is unavailable"
    );
    #[cfg(target_os = "linux")]
    let service_health = match notification_environment {
        Some(environment) => environment.connect()?,
        None => None,
    };
    let effective = config::resolve(
        &config,
        Overrides {
            api_key: args.api_key,
            model: args.model,
            base_url: args.base_url,
            trigger_corner: args.trigger_corner,
            log_level: args.log_level,
            debug_dump: args.debug_dump,
        },
        Environment::current(),
    )?;
    let mut logger = logging(effective.log_level, effective.log_filter.as_deref());
    // HTTP dependency trace messages can include private resumable-session URLs.
    // Keep the established app logging policy, but never emit transport internals.
    logger
        .filter_module("ureq", log::LevelFilter::Off)
        .filter_module("ureq_proto", log::LevelFilter::Off)
        .init();
    info!("ReMarkableBuddies starting");
    let store = remarkable_reader_buddy::reader_runtime::ordinary_store(&config, admitted_store)
        .map_err(|report| report.into_ordinary_startup_error())?;
    let ledger = remarkable_reader_buddy::conversation::Ledger::new(store.clone());
    let (dispatch, _ordinary_runtime_lifetime) = match route {
        RuntimeRoute::OrdinaryLocal => {
            let dispatch = Dispatch::local(&config, &ledger)?;
            #[cfg(target_os = "linux")]
            let dispatch = dispatch.with_regional_writer_model(effective.model.clone());
            (Some(dispatch), None)
        }
        RuntimeRoute::ExistingReader => (
            None,
            Some(remarkable_reader_buddy::mode_maintenance::admit_ordinary(
                &store,
                config.sync.enabled,
            )?),
        ),
    };
    store.snapshot_config(&config)?;
    files::atomic_json(
        &store.paths.data.join("effective-config.json"),
        &effective.sources,
    )?;
    info!("Model: {}", effective.model);
    info!("Trigger Corner: {}", effective.corner_name);
    let llm = OpenAI::new(
        effective.model,
        effective.key.into_string(),
        effective.base_url,
    );
    let reader_memory = if let Some(dispatch) = &dispatch {
        dispatch.local_memory()
    } else if config.reader_enabled() && config.memory.enabled {
        Some(Arc::new(
            remarkable_reader_buddy::memory::LocalMemory::new_local(
                store.clone(),
                config
                    .memory
                    .profile
                    .ok_or_else(|| anyhow::anyhow!("memory profile absent"))?,
            )?,
        ))
    } else {
        None
    };
    let personalization = config.personalization_snapshot()?;
    let workflow = Workflow::new(false, effective.trigger_corner, effective.debug_dump)?;
    sleep(Duration::from_millis(1000));
    let _sync_worker = match route {
        RuntimeRoute::ExistingReader => Worker::google(store.clone(), config.sync.clone())?,
        RuntimeRoute::OrdinaryLocal => Worker::isolated(
            store.clone(),
            config.sync.clone(),
            config
                .saved_path()
                .expect("loaded Config has a source path"),
        )?,
    };
    #[cfg(target_os = "linux")]
    let workflow = {
        let mut workflow = workflow;
        if let Some(health) = service_health {
            workflow.enable_service_health(health)?;
        }
        #[cfg(all(
            feature = "development-resident-bootstrap",
            feature = "development-input-diagnostics",
            not(feature = "installed-resident-output")
        ))]
        anyhow::ensure!(
            args.development_resident_output_plan.is_none() || resident_selection.is_some(),
            "development output requires approved installed resident source profile"
        );
        if let Some(selection) = resident_selection {
            workflow.configure_resident_source(selection, store.clone())?;
            #[cfg(all(
                feature = "development-resident-bootstrap",
                feature = "development-input-diagnostics",
                not(feature = "installed-resident-output")
            ))]
            if let Some(plan) = args.development_resident_output_plan.as_deref() {
                workflow.configure_development_resident_output(plan)?;
            } else {
                workflow.configure_installed_resident_output()?;
            }
            #[cfg(feature = "installed-resident-output")]
            workflow.configure_installed_resident_output()?;
        }
        workflow
    };
    let mut orchestrator = Orchestrator::new(workflow, llm, ledger);
    orchestrator.set_personalization(personalization);
    orchestrator.set_subject_memory(reader_memory);
    #[cfg(target_os = "linux")]
    let _live_personalization = if route == RuntimeRoute::OrdinaryLocal {
        match config::personalization::start_live(&config, store) {
            Ok(owner) => Some(owner),
            Err(_) => {
                log::debug!("Live personalization editor unavailable");
                None
            }
        }
    } else {
        None
    };
    info!("Initialization complete; starting main loop");
    #[cfg(all(target_os = "linux", feature = "installed-resident-output"))]
    if args.stock_notebook_reader {
        return orchestrator.run_stock_notebook_reader(&config, dispatch.as_ref());
    }
    match dispatch {
        None => orchestrator.run_reader_loop(&config),
        Some(dispatch) => orchestrator.run_local_loop(dispatch),
    }
}

fn stock_recovery() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use remarkable_reader_buddy::workflow::resident_supervisor::recovery::{
            self, RecoveryOutcome,
        };
        match recovery::run_installed()? {
            RecoveryOutcome::NoRecordedActivation => {
                println!("no-recorded-activation; stock was not inspected or changed");
            }
            RecoveryOutcome::Restored(stock) => {
                println!(
                    "stock-restored pid={} invocation={} start_requested={}",
                    stock.process.pid, stock.invocation, stock.start_requested
                );
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("installed stock recovery is supported only on Linux")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use log::{Level, LevelFilter, Log, Metadata};
    #[test]
    fn handwriting_transcription_is_exclusive_before_any_runtime() {
        assert!(Args::try_parse_from(["reader-buddy", "--handwriting-transcription"]).is_ok());
        for extra in [
            vec!["--handwriting"],
            vec!["--writer-note"],
            vec!["--model", "unused"],
            vec!["--inspect-owned-data"],
            vec!["--product-settings-operation", "inspect"],
        ] {
            let mut args = vec!["reader-buddy", "--handwriting-transcription"];
            args.extend(extra);
            assert!(Args::try_parse_from(args).is_err());
        }
    }
    #[test]
    fn handwriting_is_exclusive_before_any_runtime() {
        assert!(Args::try_parse_from(["reader-buddy", "--handwriting"]).is_ok());
        for extra in [
            vec!["--resident-stock-recovery"],
            vec!["--writer-note"],
            vec!["--model", "unused"],
            vec!["--inspect-owned-data"],
            vec!["--research-settings-operation", "inspect"],
        ] {
            let mut argv = vec!["reader-buddy", "--handwriting"];
            argv.extend(extra);
            assert!(Args::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn stock_recovery_is_exclusive_before_all_other_dispatch() {
        assert!(
            Args::try_parse_from(["reader-buddy", "--resident-stock-recovery"])
                .unwrap()
                .resident_stock_recovery
        );
        for extra in [
            vec!["--handwriting"],
            vec!["--writer-note"],
            vec!["--simulate", "scenario.json"],
            vec!["--inspect-owned-data"],
            vec!["--configuration-operation", "inspect"],
            vec!["--model-credential-operation", "inspect"],
            vec!["--api-key", "fixture-key"],
            vec!["--model", "fixture-model"],
            vec!["--base-url", "http://127.0.0.1:1"],
            vec!["--trigger-corner", "UR"],
            vec!["--debug-dump"],
            vec!["--log-level", "trace"],
            vec!["--export-note"],
        ] {
            assert!(Args::try_parse_from(
                ["reader-buddy"].into_iter().chain(extra.iter().copied())
            )
            .is_ok());
            let error = Args::try_parse_from(
                ["reader-buddy", "--resident-stock-recovery"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            )
            .err()
            .expect("exclusive recovery");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        assert!(Args::try_parse_from([
            "reader-buddy",
            "--resident-stock-recovery",
            "--unit",
            "other.service"
        ])
        .is_err());
        assert!(Args::try_parse_from([
            "reader-buddy",
            "--resident-stock-recovery",
            "--lease-directory",
            "/tmp/other"
        ])
        .is_err());
    }

    #[test]
    fn writer_rejects_valid_current_modes_before_any_runtime() {
        for extra in [
            vec!["--model-credential-operation", "inspect"],
            vec!["--credential-reference-operation", "inspect"],
            vec!["--model-settings-operation", "inspect"],
            vec!["--memory-settings-operation", "inspect"],
            vec!["--research-settings-operation", "inspect"],
            vec!["--basic-settings-operation", "inspect"],
            vec!["--configuration-operation", "inspect"],
            vec![
                "--conversation-operation",
                "prepare",
                "--conversation-input",
                "PRIVATE_INPUT_SENTINEL",
            ],
            vec![
                "--source-cache-operation",
                "prepare",
                "--source-cache-input",
                "PRIVATE_INPUT_SENTINEL",
            ],
            vec![
                "--memory-operation",
                "query",
                "--memory-input",
                "PRIVATE_INPUT_SENTINEL",
            ],
            vec![
                "--archive-operation",
                "inspect",
                "--archive-input",
                "PRIVATE_INPUT_SENTINEL",
            ],
            vec!["--sync-mode-operation", "inspect"],
            vec!["--inspect-source-cache"],
            vec!["--inspect-conversations"],
            vec!["--inspect-owned-data"],
        ] {
            assert!(
                Args::try_parse_from(["reader-buddy"].into_iter().chain(extra.iter().copied()))
                    .is_ok(),
                "fixture must be a valid other mode"
            );
            let error = Args::try_parse_from(
                ["reader-buddy", "--writer-note"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            )
            .err()
            .expect("execution modes conflict");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            assert!(!error.to_string().contains("PRIVATE_INPUT_SENTINEL"));
        }
    }

    #[test]
    fn source_cache_requires_input_and_rejects_other_execution_modes() {
        for args in [
            vec!["reader-buddy", "--source-cache-operation", "inspect"],
            vec!["reader-buddy", "--source-cache-input", "-"],
        ] {
            assert!(Args::try_parse_from(args).is_err());
        }
        for extra in [
            vec!["--api-key", "private-fixture-sentinel"],
            vec!["--model", "private-fixture-sentinel"],
            vec!["--simulate", "private-fixture-sentinel"],
            vec!["--inspect-owned-data"],
            vec!["--export-note"],
            vec!["--writer-note"],
            vec!["--credential-reference-operation", "inspect"],
            vec!["--memory-settings-operation", "inspect"],
        ] {
            let mut args = vec![
                "reader-buddy",
                "--source-cache-operation",
                "inspect",
                "--source-cache-input",
                "-",
            ];
            args.extend(extra);
            let error = Args::try_parse_from(args)
                .err()
                .expect("execution modes conflict");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
            assert!(!error.to_string().contains("private-fixture-sentinel"));
        }
        assert!(Args::try_parse_from([
            "reader-buddy",
            "--source-cache-operation",
            "inspect",
            "--source-cache-input",
            "-"
        ])
        .is_ok());
    }
    #[test]
    fn conversation_is_explicit_and_conflicts_before_startup() {
        assert!(
            Args::try_parse_from(["reader-buddy", "--conversation-operation", "prepare"]).is_err()
        );
        for extra in [
            vec!["--api-key", "synthetic-key"],
            vec!["--model", "synthetic-model"],
            vec!["--simulate", "synthetic-path"],
            vec!["--inspect-source-cache"],
        ] {
            let mut argv = vec![
                "reader-buddy",
                "--conversation-operation",
                "prepare",
                "--conversation-input",
                "-",
            ];
            argv.extend(extra);
            assert!(Args::try_parse_from(argv).is_err());
        }
        assert!(Args::try_parse_from([
            "reader-buddy",
            "--conversation-operation",
            "prepare",
            "--conversation-input",
            "-"
        ])
        .is_ok());
    }
    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[test]
    fn rm1_button_inspection_is_exclusive() {
        const FLAG: &str = "--rm1-inspect-buttons";
        assert!(
            Args::try_parse_from(["reader-buddy", FLAG])
                .unwrap()
                .rm1_inspect_buttons
        );
        for other in [
            "--rm1-inspect-services",
            "--resident-stock-recovery",
            "--stock-notebook-reader",
            "--rm1-preflight=0",
            "--writer-note",
            "--simulate",
        ] {
            assert!(Args::try_parse_from(["reader-buddy", FLAG, other]).is_err());
            assert!(Args::try_parse_from(["reader-buddy", other, FLAG]).is_err());
        }
    }

    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[test]
    fn rm1_service_inspection_is_exclusive() {
        const FLAG: &str = "--rm1-inspect-services";
        assert!(
            Args::try_parse_from(["reader-buddy", FLAG])
                .unwrap()
                .rm1_inspect_services
        );
        for other in [
            "--resident-stock-recovery",
            "--stock-notebook-reader",
            "--rm1-preflight=0",
            "--writer-note",
            "--simulate",
        ] {
            assert!(Args::try_parse_from(["reader-buddy", FLAG, other]).is_err());
            assert!(Args::try_parse_from(["reader-buddy", other, FLAG]).is_err());
        }
    }

    #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
    #[test]
    fn rm1_preflight_is_bounded_and_exclusive() {
        for seconds in [0u8, 1, 60] {
            let value = seconds.to_string();
            let args = Args::try_parse_from(["reader-buddy", "--rm1-preflight", &value]).unwrap();
            assert_eq!(args.rm1_preflight, Some(seconds));
        }
        for invalid in ["-1", "61", "256", "1.5", ""] {
            assert!(Args::try_parse_from(["reader-buddy", "--rm1-preflight", invalid]).is_err());
        }
        for other in [
            "--stock-notebook-reader",
            "--handwriting",
            "--writer-note",
            "--debug-dump",
            "--resident-stock-recovery",
        ] {
            assert!(Args::try_parse_from(["reader-buddy", "--rm1-preflight", "0", other]).is_err());
            assert!(Args::try_parse_from(["reader-buddy", other, "--rm1-preflight", "0"]).is_err());
        }
    }

    #[test]
    fn exact_requested_interface_and_defaults() {
        let mut names: Vec<_> = Args::command()
            .get_arguments()
            .filter_map(|a| a.get_long().map(str::to_owned))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "api-key",
                "archive-input",
                "archive-operation",
                "base-url",
                "basic-settings-input",
                "basic-settings-operation",
                #[cfg(target_os = "linux")]
                "capacities-oauth",
                "configuration-operation",
                "configuration-schema",
                "conversation-input",
                "conversation-operation",
                "credential-reference-input",
                "credential-reference-operation",
                "debug-dump",
                "deleted-pages",
                #[cfg(all(
                    target_os = "linux",
                    feature = "development-resident-bootstrap",
                    feature = "development-input-diagnostics",
                    not(feature = "installed-resident-output")
                ))]
                "development-resident-output-plan",
                "export-note",
                "export-portable-configuration",
                "handwriting",
                "handwriting-transcription",
                "inspect-conversations",
                "inspect-owned-data",
                "inspect-owned-data-v3",
                "inspect-portable-configuration",
                "inspect-selected-outbox",
                "inspect-source-cache",
                "log-level",
                "memory-input",
                "memory-operation",
                "memory-settings-input",
                "memory-settings-operation",
                "model",
                "model-credential-input",
                "model-credential-operation",
                "model-settings-input",
                "model-settings-operation",
                "ordinary-export-input",
                "ordinary-export-operation",
                "personalization-operation",
                "portable-configuration-input",
                "portable-configuration-operation",
                "product-settings-input",
                "product-settings-operation",
                "research-settings-input",
                "research-settings-operation",
                "resident-stock-recovery",
                "restore-input",
                "restore-operation",
                #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
                "rm1-inspect-buttons",
                #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
                "rm1-inspect-services",
                #[cfg(all(target_os = "linux", feature = "development-rm1-observation"))]
                "rm1-preflight",
                "shared-preferences-input",
                "shared-preferences-operation",
                "simulate",
                "source-cache-input",
                "source-cache-operation",
                "stock-notebook-reader",
                "sync-mode-input",
                "sync-mode-operation",
                "trigger-corner",
                "writer-note"
            ]
        );
        let args = Args::try_parse_from(["reader-buddy"]).unwrap();
        assert!(!args.resident_stock_recovery);
        assert!(!args.stock_notebook_reader);
        assert!(!args.handwriting);
        assert!(!args.handwriting_transcription);
        assert!(!args.inspect_conversations);
        assert!(args.conversation_operation.is_none());
        assert!(args.conversation_input.is_none());
        assert!(!args.inspect_source_cache);
        assert!(args.source_cache_operation.is_none());
        assert!(args.source_cache_input.is_none());
        assert!(args.restore_operation.is_none());
        assert!(args.restore_input.is_none());
        assert!(args.basic_settings_operation.is_none());
        assert!(args.basic_settings_input.is_none());
        assert!(args.configuration_operation.is_none());
        assert!(args.export_portable_configuration.is_none());
        assert!(args.inspect_portable_configuration.is_none());
        assert!(args.portable_configuration_operation.is_none());
        assert!(args.portable_configuration_input.is_none());
        assert!(args.shared_preferences_operation.is_none());
        assert!(args.shared_preferences_input.is_none());
        assert!(args.research_settings_operation.is_none());
        assert!(args.research_settings_input.is_none());
        assert!(args.model.is_none());
        assert!(args.trigger_corner.is_none());
        assert!(!args.debug_dump);
        assert!(!args.inspect_owned_data);
        assert!(!args.export_note);
        assert!(!args.writer_note);
        assert!(
            Args::try_parse_from(["reader-buddy", "--writer-note"])
                .unwrap()
                .writer_note
        );
        assert!(
            Args::try_parse_from(["reader-buddy", "--export-note"])
                .unwrap()
                .export_note
        );
        for flag in [
            "--once",
            "--no-trigger",
            "--screenshot-only",
            "--input-png",
            "--save-screenshot",
            "--no-draw",
            "--debug",
        ] {
            assert!(
                Args::try_parse_from(["reader-buddy", flag]).is_err(),
                "{flag}"
            );
        }
    }

    #[test]
    fn conversation_inventory_conflicts_with_every_existing_argument() {
        let command = Args::command();
        for argument in command.get_arguments() {
            let Some(long) = argument.get_long() else {
                continue;
            };
            if matches!(long, "inspect-conversations" | "deleted-pages") {
                continue;
            }
            let mut argv = vec![
                "reader-buddy".to_owned(),
                "--inspect-conversations".into(),
                format!("--{long}"),
            ];
            if argument.get_action().takes_values() {
                let value = argument
                    .get_value_parser()
                    .possible_values()
                    .and_then(|mut values| values.next())
                    .map(|v| v.get_name().to_owned())
                    .unwrap_or_else(|| {
                        if long == "log-level" {
                            "info".into()
                        } else {
                            "synthetic-inventory-conflict".into()
                        }
                    });
                argv.push(value);
            }
            let error = Args::try_parse_from(argv)
                .err()
                .expect("inventory must reject ignored arguments");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{long}: {error}"
            );
        }
    }

    #[test]
    fn deleted_pages_requires_ordinary_inventory_and_inherits_its_conflicts() {
        assert!(Args::try_parse_from(["reader-buddy", "--deleted-pages"]).is_err());
        let argv = ["reader-buddy", "--inspect-conversations", "--deleted-pages"];
        let args = Args::try_parse_from(argv).unwrap();
        assert!(args.deleted_pages);
        assert!(Args::try_parse_from(argv.into_iter().chain(["--writer-note"])).is_err());
    }

    #[test]
    fn schema_discovery_is_exclusive_with_every_other_argument() {
        for selector in [
            "configuration-schema",
            "inspect-owned-data-v3",
            "inspect-selected-outbox",
        ] {
            for argument in Args::command().get_arguments() {
                let Some(long) = argument.get_long() else {
                    continue;
                };
                if long == selector {
                    continue;
                }
                let mut argv = vec![
                    "reader-buddy".to_owned(),
                    format!("--{selector}"),
                    format!("--{long}"),
                ];
                if argument.get_action().takes_values() {
                    argv.push(
                        argument
                            .get_value_parser()
                            .possible_values()
                            .and_then(|mut values| values.next())
                            .map(|v| v.get_name().to_owned())
                            .unwrap_or_else(|| {
                                if long == "log-level" {
                                    "info".into()
                                } else {
                                    "PRIVATE_SCHEMA_INPUT".into()
                                }
                            }),
                    );
                }
                let error = Args::try_parse_from(argv)
                    .err()
                    .expect("schema discovery must be exclusive");
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::ArgumentConflict,
                    "{long}: {error}"
                );
                assert!(!error.to_string().contains("PRIVATE_SCHEMA_INPUT"));
            }
        }
    }

    #[test]
    fn research_input_rejects_every_unrelated_argument_before_startup() {
        for argument in Args::command().get_arguments() {
            let Some(long) = argument.get_long() else {
                continue;
            };
            if long.starts_with("research-settings-") {
                continue;
            }
            let mut argv = vec![
                "reader-buddy".to_owned(),
                "--research-settings-input".into(),
                "-".into(),
                format!("--{long}"),
            ];
            if argument.get_action().takes_values() {
                let value = argument
                    .get_value_parser()
                    .possible_values()
                    .and_then(|mut values| values.next())
                    .map(|v| v.get_name().to_owned())
                    .unwrap_or_else(|| {
                        if long == "log-level" {
                            "info".into()
                        } else {
                            "synthetic-conflict".into()
                        }
                    });
                argv.push(value);
            }
            let error = Args::try_parse_from(argv)
                .err()
                .expect("research input must reject unrelated arguments");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{long}: {error}"
            );
        }
    }

    #[test]
    fn simulation_rejects_ignored_overrides_but_accepts_logging() {
        assert!(Args::try_parse_from([
            "reader-buddy",
            "--simulate",
            "scenario.json",
            "--log-level",
            "warn"
        ])
        .is_ok());
        for extra in [
            vec!["--api-key", "fixture-secret"],
            vec!["--model", "m"],
            vec!["--base-url", "url"],
            vec!["--trigger-corner", "UR"],
            vec!["--debug-dump"],
        ] {
            let error = Args::try_parse_from(
                ["reader-buddy", "--simulate", "scenario.json"]
                    .into_iter()
                    .chain(extra),
            )
            .err()
            .unwrap()
            .to_string();
            assert!(!error.contains("fixture-secret"));
        }
    }

    #[test]
    fn personalization_rejects_runtime_overrides() {
        for operation in ["inspect", "set", "disable", "clear"] {
            assert!(Args::try_parse_from([
                "reader-buddy",
                "--personalization-operation",
                operation
            ])
            .is_ok());
            for extra in [
                vec!["--api-key", "fixture-secret"],
                vec!["--model", "model"],
                vec!["--base-url", "url"],
                vec!["--trigger-corner", "UR"],
                vec!["--debug-dump"],
                vec!["--log-level", "trace"],
                vec!["--simulate", "scenario.json"],
                vec!["--export-note"],
                vec!["--writer-note"],
            ] {
                assert!(Args::try_parse_from(
                    ["reader-buddy", "--personalization-operation", operation]
                        .into_iter()
                        .chain(extra)
                )
                .is_err());
            }
        }
    }

    #[test]
    fn prepared_export_rejects_runtime_overrides_without_echoing_credentials() {
        for extra in [
            vec!["--api-key", "fixture-secret"],
            vec!["--model", "model"],
            vec!["--base-url", "url"],
            vec!["--trigger-corner", "UR"],
            vec!["--debug-dump"],
            vec!["--log-level", "trace"],
            vec!["--simulate", "scenario.json"],
            vec!["--personalization-operation", "inspect"],
        ] {
            let error =
                Args::try_parse_from(["reader-buddy", "--export-note"].into_iter().chain(extra))
                    .err()
                    .unwrap()
                    .to_string();
            assert!(!error.contains("fixture-secret"));
        }
    }

    fn enabled(logger: &env_logger::Logger, target: &str, level: Level) -> bool {
        logger.enabled(&Metadata::builder().target(target).level(level).build())
    }

    #[test]
    fn logging_default_and_override_precedence() {
        let default = logging(None, None).build();
        for target in ["reader_buddy", "remarkable_reader_buddy::workflow"] {
            assert!(enabled(&default, target, Level::Debug));
            assert!(!enabled(&default, target, Level::Trace));
        }
        assert!(!enabled(&default, "ureq", Level::Debug));
        assert!(enabled(&default, "ureq", Level::Info));
        let env = logging(None, Some("error,remarkable_reader_buddy=trace")).build();
        assert!(enabled(&env, "remarkable_reader_buddy", Level::Trace));
        assert!(!enabled(&env, "reader_buddy", Level::Info));
        let cli = logging(Some(LevelFilter::Warn), Some("trace")).build();
        assert!(!enabled(&cli, "remarkable_reader_buddy", Level::Info));
        assert!(enabled(&cli, "ureq", Level::Warn));
        for level in ["off", "error", "warn", "info", "debug", "trace"] {
            assert!(Args::try_parse_from(["reader-buddy", "--log-level", level]).is_ok());
        }
        assert!(Args::try_parse_from(["reader-buddy", "--log-level", "verbose"]).is_err());
    }
}
