// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;
use ztransfer_core::client::{PullOptions, UploadOptions, ZTransferClient};
use ztransfer_core::crypto::{derive_session_secret, now_unix_secs, DeviceIdentity};
use ztransfer_core::fault::{FaultInjector, FaultRule};
use ztransfer_core::protocol::{ConflictPolicy, TransferStatus, DEFAULT_CHUNK_SIZE};
use ztransfer_core::server::{start_server, AcceptPolicy, ServerConfig};
use ztransfer_core::storage::{build_file_manifest, compute_file_sha256};
use ztransfer_core::store::{PairedPeer, PullOfferRecord, StateStore};

#[derive(Parser)]
#[command(
    name = "ztransfer-cli",
    about = "ZTransfer portable core CLI & multi-process test runner"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Generate or load a persistent device identity and print its SHA-256 fingerprint.
    InitIdentity {
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long, default_value = "ZTransfer Node")]
        display_name: String,
    },
    /// Record a mutually paired peer into a local SQLite state store.
    Pair {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        local_identity: PathBuf,
        #[arg(long)]
        peer_fingerprint: String,
        #[arg(long, default_value = "Paired Peer")]
        peer_name: String,
        #[arg(long)]
        session_id: String,
        #[arg(long)]
        pairing_nonce: String,
    },
    /// Create an outgoing pull offer (Server/PC -> Client/Phone) in the server's SQLite store.
    Offer {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        local_identity: PathBuf,
        #[arg(long)]
        peer_fingerprint: String,
        #[arg(long)]
        source_file: PathBuf,
        #[arg(long)]
        relative_path: String,
        #[arg(long)]
        transfer_id: Option<String>,
        #[arg(long, default_value_t = DEFAULT_CHUNK_SIZE)]
        chunk_size: u32,
    },
    /// Run an mTLS ZTransfer server listening on a local interface.
    Serve {
        #[arg(long)]
        bind: SocketAddr,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        receive_dir: PathBuf,
        /// Optional path to write the actual bound host:port once listening.
        #[arg(long)]
        ready_file: Option<PathBuf>,
        /// Reject all incoming upload proposals with this reason (test helper).
        #[arg(long)]
        reject_reason: Option<String>,
        /// Deterministic fault injection spec `<point>[:<chunk>][:error|exit]` (test helper).
        #[arg(long)]
        fault_inject: Option<String>,
    },
    /// Upload a file to a paired ZTransfer server (resumable by transfer_id).
    Send {
        #[arg(long)]
        server_addr: SocketAddr,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        peer_fingerprint: String,
        #[arg(long)]
        source_file: PathBuf,
        #[arg(long)]
        relative_path: String,
        #[arg(long)]
        transfer_id: Option<String>,
        #[arg(long, default_value_t = DEFAULT_CHUNK_SIZE)]
        chunk_size: u32,
        /// Allow only a single outstanding data request (comparison or low memory).
        #[arg(long)]
        single_stream: bool,
        #[arg(long, default_value = "rename")]
        conflict_policy: String,
    },
    /// Pull an offered file from a paired ZTransfer server (resumable by transfer_id).
    Pull {
        #[arg(long)]
        server_addr: SocketAddr,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        peer_fingerprint: String,
        #[arg(long)]
        transfer_id: String,
        #[arg(long)]
        receive_dir: PathBuf,
        #[arg(long, default_value = "rename")]
        conflict_policy: String,
        #[arg(long)]
        fault_inject: Option<String>,
        /// Disable read-ahead and keep only one chunk in memory.
        #[arg(long)]
        single_stream: bool,
    },
    /// Query durable transfer status from a paired ZTransfer server.
    Status {
        #[arg(long)]
        server_addr: SocketAddr,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        peer_fingerprint: String,
        #[arg(long)]
        transfer_id: String,
    },
    /// Compute streaming SHA-256 and exact byte length of a local file.
    HashFile {
        #[arg(long)]
        file: PathBuf,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        eprintln!("ERROR: {err}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> ztransfer_core::error::Result<()> {
    match cli.command {
        Commands::InitIdentity {
            identity_file,
            display_name,
        } => {
            let id = DeviceIdentity::load_or_generate(&identity_file, display_name)?;
            println!(
                "{}",
                serde_json::json!({
                    "fingerprint": id.fingerprint,
                    "display_name": id.display_name,
                })
            );
        }
        Commands::Pair {
            db,
            local_identity,
            peer_fingerprint,
            peer_name,
            session_id,
            pairing_nonce,
        } => {
            let id = DeviceIdentity::load_from_file(&local_identity)?;
            let store = StateStore::open(&db)?;
            let secret = derive_session_secret(
                &pairing_nonce,
                &session_id,
                &id.fingerprint,
                &peer_fingerprint,
            );
            store.upsert_paired_peer(&PairedPeer {
                peer_fingerprint: peer_fingerprint.clone(),
                display_name: peer_name,
                session_id,
                session_secret: secret,
                paired_at: now_unix_secs(),
                trusted: true,
                auto_accept: false,
                default_save_dir: None,
            })?;
            println!(
                "{}",
                serde_json::json!({ "paired": true, "peer_fingerprint": peer_fingerprint })
            );
        }
        Commands::Offer {
            db,
            local_identity,
            peer_fingerprint,
            source_file,
            relative_path,
            transfer_id,
            chunk_size,
        } => {
            let id = DeviceIdentity::load_from_file(&local_identity)?;
            let store = StateStore::open(&db)?;
            let tid = transfer_id.unwrap_or_else(|| Uuid::new_v4().to_string());
            let manifest = build_file_manifest(&source_file, &relative_path, chunk_size)?;
            let (_, full_sha) = compute_file_sha256(&source_file)?;
            store.create_pull_offer(&PullOfferRecord {
                transfer_id: tid.clone(),
                sender_fingerprint: id.fingerprint,
                receiver_fingerprint: peer_fingerprint,
                source_path: source_file,
                manifest,
                expected_file_sha256: full_sha.clone(),
                status: TransferStatus::Proposed,
            })?;
            println!(
                "{}",
                serde_json::json!({ "transfer_id": tid, "expected_file_sha256": full_sha })
            );
        }
        Commands::Serve {
            bind,
            identity_file,
            db,
            receive_dir,
            ready_file,
            reject_reason,
            fault_inject,
        } => {
            let identity = DeviceIdentity::load_from_file(&identity_file)?;
            let store = StateStore::open(&db)?;
            let accept_policy = match reject_reason {
                Some(reason) => AcceptPolicy::RejectAll(reason),
                None => AcceptPolicy::AutoAccept,
            };
            let fault_injector = match fault_inject {
                Some(spec) => FaultInjector::with_rule(FaultRule::parse_cli_spec(&spec)?),
                None => FaultInjector::none(),
            };
            let running = start_server(ServerConfig {
                bind_addr: bind,
                receive_dir,
                identity,
                store,
                accept_policy,
                fault_injector,
            })
            .await?;

            if let Some(rf) = ready_file {
                std::fs::write(&rf, running.local_addr.to_string())?;
            }
            println!(
                "{}",
                serde_json::json!({ "listening": running.local_addr.to_string() })
            );

            tokio::signal::ctrl_c().await.ok();
            running.shutdown().await;
        }
        Commands::Send {
            server_addr,
            identity_file,
            db,
            peer_fingerprint,
            source_file,
            relative_path,
            transfer_id,
            chunk_size,
            single_stream,
            conflict_policy,
        } => {
            let identity = DeviceIdentity::load_from_file(&identity_file)?;
            let store = StateStore::open(&db)?;
            let peer = store.get_paired_peer(&peer_fingerprint)?.ok_or_else(|| {
                ztransfer_core::error::CoreError::AuthInvalidOrExpired(
                    "peer not paired in local store".into(),
                )
            })?;
            let client =
                ZTransferClient::new(server_addr, identity, peer_fingerprint, peer.session_secret)?
                    .with_single_stream(single_stream);
            let tid = transfer_id.unwrap_or_else(|| Uuid::new_v4().to_string());
            let policy = if conflict_policy == "reject" {
                ConflictPolicy::Reject
            } else {
                ConflictPolicy::Rename
            };
            let summary = client
                .upload_file(UploadOptions {
                    transfer_id: tid,
                    source_path: source_file,
                    relative_path,
                    chunk_size,
                    conflict_policy: policy,
                    token_ttl_secs: 600,
                    max_retries: 2,
                    cancel_flag: Arc::new(AtomicBool::new(false)),
                    custom_chunk_order: None,
                    override_auth_token: None,
                    progress_cb: None,
                })
                .await?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Commands::Pull {
            server_addr,
            identity_file,
            db,
            peer_fingerprint,
            transfer_id,
            receive_dir,
            conflict_policy,
            fault_inject,
            single_stream,
        } => {
            let identity = DeviceIdentity::load_from_file(&identity_file)?;
            let store = StateStore::open(&db)?;
            let peer = store.get_paired_peer(&peer_fingerprint)?.ok_or_else(|| {
                ztransfer_core::error::CoreError::AuthInvalidOrExpired(
                    "peer not paired in local store".into(),
                )
            })?;
            let client =
                ZTransferClient::new(server_addr, identity, peer_fingerprint, peer.session_secret)?
                    .with_single_stream(single_stream);
            let policy = if conflict_policy == "reject" {
                ConflictPolicy::Reject
            } else {
                ConflictPolicy::Rename
            };
            let fault_injector = match fault_inject {
                Some(spec) => FaultInjector::with_rule(FaultRule::parse_cli_spec(&spec)?),
                None => FaultInjector::none(),
            };
            let summary = client
                .pull_file(
                    &store,
                    PullOptions {
                        transfer_id,
                        receive_dir,
                        conflict_policy: policy,
                        token_ttl_secs: 600,
                        max_retries: 2,
                        cancel_flag: Arc::new(AtomicBool::new(false)),
                        fault_injector,
                        progress_cb: None,
                    },
                )
                .await?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Commands::Status {
            server_addr,
            identity_file,
            db,
            peer_fingerprint,
            transfer_id,
        } => {
            let identity = DeviceIdentity::load_from_file(&identity_file)?;
            let store = StateStore::open(&db)?;
            let peer = store.get_paired_peer(&peer_fingerprint)?.ok_or_else(|| {
                ztransfer_core::error::CoreError::AuthInvalidOrExpired(
                    "peer not paired in local store".into(),
                )
            })?;
            let client =
                ZTransferClient::new(server_addr, identity, peer_fingerprint, peer.session_secret)?;
            let st = client.get_status(&transfer_id).await?;
            println!("{}", serde_json::to_string(&st)?);
        }
        Commands::HashFile { file } => {
            let (size, sha) = compute_file_sha256(&file)?;
            println!(
                "{}",
                serde_json::json!({ "size_bytes": size, "sha256": sha })
            );
        }
    }
    Ok(())
}
