//! The Subtle Native Core service: a DICOM node that enhances accepted series and sends them on.

use std::path::PathBuf;

mod licensing;
mod sitecheck;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use native_core::{Config, Product, ProductFactory, Service};
use supspect::product::{SupSpect, SupSpectConfig};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Service configuration file.
    #[arg(long, global = true, default_value = "/etc/subtle/native/config.toml")]
    config: PathBuf,

    /// Only validate the configuration, then exit.
    #[arg(long)]
    check: bool,

    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create this appliance's key and write the request for a license; run it with sudo.
    Provision(licensing::Provision),
    /// Install or show the license; run it with sudo.
    #[command(subcommand)]
    License(licensing::LicenseCmd),
    /// Check this machine against the appliance's minimum requirements, then run a canary job through the
    /// configured service; exits with 1 when any check fails.
    SiteCheck {
        /// Check only the hardware and platform, without a configuration.
        #[arg(long)]
        hardware_only: bool,
        /// Skip loading the model and the canary inference.
        #[arg(long)]
        skip_inference: bool,
        /// The appliance has no GPU: skip the GPU checks when no configuration says otherwise.
        #[arg(long)]
        no_gpu: bool,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,dicom_ul=warn".into()),
        )
        .init();
    let args = Args::parse();
    #[cfg(feature = "test-keys")]
    eprintln!("{}", native_core::license::TEST_KEYS_WARNING);
    match args.command {
        Some(Cmd::SiteCheck { hardware_only, skip_inference, no_gpu }) => {
            let ok = site_check(&args.config, hardware_only, skip_inference, no_gpu);
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some(Cmd::Provision(p)) => return licensing::provision(&p),
        Some(Cmd::License(c)) => return licensing::run(&c),
        None => {}
    }
    let config = Config::load(&args.config)?;
    let product_configs = parse_products(&config)?;
    if args.check {
        println!("{}: configuration is valid", args.config.display());
        return Ok(());
    }

    let output = config.output.clone();
    let factory: ProductFactory = Box::new(move || {
        let mut products: Vec<Box<dyn Product>> = Vec::new();
        for p in &product_configs {
            match p {
                ProductConfig::SupSpect(c) => products.push(Box::new(SupSpect::new(c, &output)?)),
            }
        }
        Ok(products)
    });
    let service = Service::start(config, factory)?;
    service.wait();
    bail!("service stopped unexpectedly")
}

fn site_check(config_path: &std::path::Path, hardware_only: bool, skip_inference: bool, no_gpu: bool) -> bool {
    let host = sitecheck::Host::real();
    println!("Subtle Native Core site check");
    let loaded = Config::load(config_path).and_then(|c| Ok((parse_products(&c)?, c)));
    // A configuration decides whether a GPU is needed; without one, --no-gpu does.
    let needs_gpu = match &loaded {
        Ok((products, _)) => products.iter().any(ProductConfig::needs_gpu),
        Err(_) => !no_gpu,
    };
    let mut checks = sitecheck::hardware(&host, needs_gpu);
    if !hardware_only {
        match loaded {
            Ok((products, config)) => checks.extend(sitecheck::service(&config, &products, skip_inference, &host)),
            Err(e) => checks.push(sitecheck::Check {
                group: "Service",
                name: "Configuration".into(),
                status: sitecheck::Status::Fail,
                detail: format!("{e:#}; pass --config, or --hardware-only to skip the service checks"),
            }),
        }
    }
    sitecheck::report(&checks)
}

enum ProductConfig {
    SupSpect(SupSpectConfig),
}

impl ProductConfig {
    /// Whether the product runs on a GPU, so the appliance must have one.
    fn needs_gpu(&self) -> bool {
        match self {
            ProductConfig::SupSpect(c) => c.device != supspect::device::DeviceChoice::Cpu,
        }
    }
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
