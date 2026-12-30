//! `subtle-nativecore-license`: encrypts models and signs licenses and revocation lists.
//!
//! `subtle-portal` runs it, one call per license, and is the only place that issues licenses. `root init` and
//! `issuing new` run on the offline computer that holds the root key. Results go to standard output as one JSON
//! object, errors to standard error with exit code 1.

mod keys;
mod tool;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use tool::{IssueArgs, ModelArgs, RevokeArgs};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Holds the license keys: root/, issuing/ and models/.
    #[arg(long, env = "SUBTLE_LICENSE_HOME", global = true, default_value = "license-keys")]
    home: PathBuf,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// The offline root key.
    #[command(subcommand)]
    Root(RootCmd),
    /// The issuing keys that sign licenses.
    #[command(subcommand)]
    Issuing(IssuingCmd),
    /// Models and their data keys.
    #[command(subcommand)]
    Model(ModelCmd),
    /// Issue a license for a provisioning request.
    Issue(IssueArgs),
    /// Issue the next revocation list, which keeps everything already revoked.
    Revoke(RevokeArgs),
    /// Check a license or revocation list and print what it says.
    Verify {
        file: PathBuf,
        /// A root public key file, root/<id>.pub; without it, the keys built into the program are used.
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum RootCmd {
    /// Create a root key; run it offline.
    Init {
        #[arg(long)]
        id: String,
    },
}

#[derive(Subcommand)]
enum IssuingCmd {
    /// Create an issuing key and certify it with a root key; run it offline.
    New {
        #[arg(long)]
        id: String,
        /// The root key file.
        #[arg(long)]
        root: PathBuf,
        /// How long the key may sign.
        #[arg(long, default_value_t = 730)]
        days: i64,
    },
}

#[derive(Subcommand)]
enum ModelCmd {
    /// Encrypt a .pth or .safetensors model with a new data key.
    Encrypt(ModelArgs),
}

fn main() -> Result<()> {
    let args = Args::parse();
    let home = keys::Home(args.home);
    let now = tool::now();
    let result = match args.command {
        Cmd::Root(RootCmd::Init { id }) => home.new_root(&id)?,
        Cmd::Issuing(IssuingCmd::New { id, root, days }) => home.new_issuing(&id, &root, days, now)?,
        Cmd::Model(ModelCmd::Encrypt(a)) => tool::encrypt_model(&home, &a)?,
        Cmd::Issue(a) => tool::issue(&home, &a, now)?,
        Cmd::Revoke(a) => tool::revoke(&home, &a, now)?,
        Cmd::Verify { file, root } => tool::verify(&file, root.as_deref())?,
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
