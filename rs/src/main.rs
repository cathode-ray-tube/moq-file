use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand};
use moq_net::track::Subscription;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};
use tokio::task::JoinSet;

const CATALOG_TRACK: &str = "catalog.json";
const NO_TIMESTAMP: u64 = u64::MAX;

#[derive(Parser)]
#[command(name = "moq-file", about = "Record raw frames from a MoQ broadcast")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Record {
        relay_url: String,
        broadcast_name: String,

        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Record {
            relay_url,
            broadcast_name,
            output,
        } => {
            let output = output.unwrap_or_else(|| {
                PathBuf::from(format!("{}.moq-raw", safe_component(&broadcast_name)))
            });

            fs::create_dir_all(&output)?;

            let origin = moq_tokio::origin::spawn();
            let consumer = origin.consume();

            let url = url::Url::parse(&relay_url)
                .with_context(|| format!("parsing relay URL `{relay_url}`"))?;

            let client = moq_tokio::connect::Config::default()
                .init(moq_tokio::quic::Config::default())
                .context("initializing subscriber client")?;

            let connection = client
                .with_subscriber(origin)
                .connect(url)
                .await
                .context("connecting to relay")?;

            let recording = record_broadcast(
                consumer,
                &broadcast_name,
                &output,
            );

            tokio::select! {
                result = recording => result?,
                result = connection.closed() => {
                    result.context("relay connection closed")?;
                    Err(anyhow!("relay connection ended before recording completed"))?;
                }
            }
        }
    }

    Ok(())
}

async fn record_broadcast(
    origin: moq_net::origin::Consumer,
    broadcast_name: &str,
    output: &Path,
) -> Result<()> {
    let broadcast = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        origin.routed_broadcast(broadcast_name),
    )
    .await
    .context("timed out waiting for broadcast")?
    .with_context(|| format!("resolving broadcast `{broadcast_name}`"))?;

    // Save the catalog track's frames raw. This subscription is separate from
    // the Hang catalog reader below, which reads the catalog to find track names.
    let catalog_track = broadcast
        .track(CATALOG_TRACK)
        .context("looking up catalog track")?;

    let catalog_path = output.join("catalog.frames.moq");
    let mut tasks = JoinSet::new();
    tasks.spawn(record_track(catalog_track, catalog_path));

    // Read the catalog for track discovery. Media track payloads are not decoded.
    let mut catalog = hang::Catalog::<()>::subscribe(&broadcast)
        .await
        .context("subscribing to Hang catalog")?;

    let info = catalog
        .next()
        .await
        .context("reading Hang catalog")?
        .ok_or_else(|| anyhow!("catalog track ended without a catalog"))?
        .value;

    // The supplied example demonstrates video renditions. Add audio/other
    // sections here once their shapes are confirmed for this Hang version.
    for (name, config) in info.video.renditions.iter() {
        let track_name = hang::catalog::Reference::track(config, name);
        let track = broadcast
            .track(&track_name)
            .with_context(|| format!("looking up video track `{track_name}`"))?;

        let path = output.join(format!("{}.frames.moq", safe_component(&track_name)));
        tasks.spawn(record_track(track, path));
    }

    while let Some(result) = tasks.join_next().await {
        result.context("track recorder task panicked")??;
    }

    Ok(())
}

async fn record_track(
    track: moq_net::track::Consumer,
    path: PathBuf,
) -> Result<()> {
    let mut subscriber = track
        .subscribe(Subscription::default())
        .await
        .with_context(|| format!("subscribing to {}", path.display()))?;

    let file = File::create(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    let mut output = BufWriter::new(file);

    while let Some(mut group) = subscriber
        .recv_group()
        .await
        .with_context(|| format!("receiving group for {}", path.display()))?
    {
        while let Some(frame) = group
            .read_frame()
            .await
            .with_context(|| format!("reading frame for {}", path.display()))?
        {
            let timestamp = frame.timestamp.value();
            let length = u64::try_from(frame.payload.len())
                .context("frame payload too large")?;

            output.write_all(&timestamp.to_be_bytes())?;
            output.write_all(&length.to_be_bytes())?;
            output.write_all(&frame.payload)?;
        }
    }

    output.flush()?;
    Ok(())
}

fn safe_component(input: &str) -> String {
    let mut out = String::new();

    for byte in input.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }

    if out.is_empty() {
        "empty".to_owned()
    } else {
        out
    }
}
