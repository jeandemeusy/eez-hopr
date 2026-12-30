//! Host of the EEZ block validation program: fetches a block and its witness from
//! an L2 node, runs the guest in SP1 and checks what it committed.

mod inputs;

use std::path::PathBuf;
use std::time::Instant;

use clap::{Args, Parser, Subcommand};
use eez_zk_lib::{Input, PublicValues};
use eyre::{Result, WrapErr, bail, ensure, eyre};
use inputs::{Fixture, Source};
use sp1_sdk::blocking::{ProveRequest, Prover, ProverClient};
use sp1_sdk::{Elf, HashableKey, ProvingKey, SP1Stdin, include_elf};

const ELF: Elf = include_elf!("eez-zk-program");

#[derive(Parser)]
#[command(about = "Prove the execution of an EEZ L2 block with SP1")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the guest without proving and report its cycle count.
    Execute {
        #[command(flatten)]
        block: BlockArgs,
        /// Flip one byte of the witness state root node; the guest must then fail.
        #[arg(long)]
        tamper: bool,
    },
    /// Prove the block on the CPU and verify the proof.
    Prove {
        #[command(flatten)]
        block: BlockArgs,
        /// Produce a compressed proof instead of a core proof.
        #[arg(long)]
        compressed: bool,
    },
}

#[derive(Args)]
struct BlockArgs {
    /// L2 block number.
    #[arg(long)]
    block: u64,
    /// L2 RPC endpoint; needs the `debug` namespace.
    #[arg(long, default_value = "http://127.0.0.1:57325")]
    rpc: String,
    /// Genesis file whose `config` the block is executed under.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures/l2-genesis.json"))]
    genesis: PathBuf,
    /// Read the block from the fixtures instead of the RPC.
    #[arg(long)]
    offline: bool,
    /// Directory of the saved blocks.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../fixtures"))]
    fixtures: PathBuf,
}

impl BlockArgs {
    fn load(&self) -> Result<(Input, Fixture)> {
        let source = Source {
            rpc: (!self.offline).then_some(self.rpc.as_str()),
            fixtures: &self.fixtures,
        };
        let fixture = source.block(self.block)?;
        let input = fixture.input(inputs::chain_config(&self.genesis)?)?;
        Ok((input, fixture))
    }
}

fn main() -> Result<()> {
    sp1_sdk::utils::setup_logger();
    match Cli::parse().command {
        Command::Execute { block, tamper } => execute(&block, tamper),
        Command::Prove { block, compressed } => prove(&block, compressed),
    }
}

fn stdin(input: &Input) -> SP1Stdin {
    let mut stdin = SP1Stdin::new();
    stdin.write(input);
    stdin
}

fn execute(args: &BlockArgs, tamper: bool) -> Result<()> {
    let (mut input, fixture) = args.load()?;
    if tamper {
        inputs::tamper(&mut input, fixture.header("parentStateRoot")?)?;
    }
    let client = ProverClient::builder().cpu().build();
    let started = Instant::now();
    let (output, report) = client
        .execute(ELF, stdin(&input))
        .run()
        .map_err(|error| eyre!("execution failed: {error}"))?;
    let elapsed = started.elapsed();

    if tamper {
        ensure!(
            report.exit_code != 0,
            "the guest accepted a tampered witness"
        );
        println!(
            "tampered witness rejected, guest exit code {}",
            report.exit_code
        );
        return Ok(());
    }
    if report.exit_code != 0 {
        bail!("guest failed with exit code {}", report.exit_code);
    }
    check(output.as_slice(), &input, &fixture)?;
    println!("cycles:          {}", report.total_instruction_count());
    println!("syscalls:        {}", report.total_syscall_count());
    println!("execution time:  {elapsed:.2?}");
    Ok(())
}

fn prove(args: &BlockArgs, compressed: bool) -> Result<()> {
    let (input, fixture) = args.load()?;
    let client = ProverClient::builder().cpu().build();

    let started = Instant::now();
    let key = client.setup(ELF).wrap_err("key setup failed")?;
    println!("verification key: {}", key.verifying_key().bytes32());
    println!("setup time:      {:.2?}", started.elapsed());

    let started = Instant::now();
    let request = client.prove(&key, stdin(&input));
    let request = if compressed {
        request.compressed()
    } else {
        request.core()
    };
    let proof = request
        .run()
        .map_err(|error| eyre!("proving failed: {error}"))?;
    println!("proving time:    {:.2?}", started.elapsed());

    let started = Instant::now();
    client
        .verify(&proof, key.verifying_key(), None)
        .wrap_err("proof verification failed")?;
    println!("proof verified:  true ({:.2?})", started.elapsed());
    check(proof.public_values.as_slice(), &input, &fixture)
}

/// Print the committed values and compare them with the block's header.
fn check(committed: &[u8], input: &Input, fixture: &Fixture) -> Result<()> {
    let values = PublicValues::decode(committed)
        .ok_or_else(|| eyre!("the guest committed {} bytes", committed.len()))?;
    println!("block number:      {}", values.block_number);
    println!("block hash:        {}", values.block_hash);
    println!("parent hash:       {}", values.parent_hash);
    println!("parent state root: {}", values.parent_state_root);
    println!("post state root:   {}", values.post_state_root);
    println!("chain config hash: {}", values.chain_config_hash);
    fixture.check(&values, &input.chain_config)?;
    println!("public values match the block headers");
    Ok(())
}
