//! The Subtle Native Core service: a DICOM node that enhances accepted series and sends them on.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;
use native_core::{Config, Product, ProductFactory, Service};
use supspect::product::{SupSpect, SupSpectConfig};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Service configuration file.
    #[arg(long, default_value = "/etc/subtle/core.toml")]
    config: PathBuf,

    /// Only validate the configuration, then exit.
    #[arg(long)]
    check: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,dicom_ul=warn".into()),
        )
        .init();
    let args = Args::parse();
    let config = Config::load(&args.config)?;
    let product_configs = parse_products(&config)?;
    if args.check {
        println!("{}: configuration is valid", args.config.display());
        return Ok(());
    }

    let factory: ProductFactory = Box::new(move || {
        let mut products: Vec<Box<dyn Product>> = Vec::new();
        for p in &product_configs {
            match p {
                ProductConfig::SupSpect(c) => products.push(Box::new(SupSpect::new(c)?)),
            }
        }
        Ok(products)
    });
    let service = Service::start(config, factory)?;
    service.wait();
    bail!("service stopped unexpectedly")
}

enum ProductConfig {
    SupSpect(SupSpectConfig),
}

/// Products are installed by their `[products.<name>]` table; an unknown name is an error.
fn parse_products(config: &Config) -> Result<Vec<ProductConfig>> {
    let mut out = Vec::new();
    for (name, value) in &config.products {
        match name.as_str() {
            "supspect" => {
                let c: SupSpectConfig = value.clone().try_into().context("in [products.supspect]")?;
                out.push(ProductConfig::SupSpect(c));
            }
            other => bail!("unknown product [products.{other}]"),
        }
    }
    if out.is_empty() {
        tracing::warn!("no products configured: every series will be skipped");
    }
    Ok(out)
}
