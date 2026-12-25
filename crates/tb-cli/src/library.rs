//! `workload` and `variant` commands.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail};
use tb_core::{
    InputStep, LaunchSpec, MarkerTrim, Os, StopCondition, ThroughputRule, Variant, Workload,
    WorkloadKind,
};
use tb_store::Store;

#[derive(clap::Subcommand)]
pub enum WorkloadCommand {
    /// List the workloads and their variants
    List,
    /// Add a workload: the thing being tested
    Add(AddWorkload),
    /// Add a variant: one way to run a workload
    AddVariant(AddVariant),
    /// Print a workload as JSON
    Show { workload: String },
    /// Add or replace a workload from a JSON file made by `show`
    Load { file: PathBuf },
    /// Remove a workload from the library. Its results are kept
    Remove { workload: String },
    /// Remove one variant of a workload
    RemoveVariant { workload: String, variant: String },
}

#[derive(clap::Args)]
pub struct AddWorkload {
    name: String,
    #[arg(long, default_value = "")]
    note: String,
    /// Measure frame timing (for games and other programs that draw continuously)
    #[arg(long)]
    frames: bool,
    /// Stop each run after this many seconds instead of waiting for the program to exit
    #[arg(long, value_name = "S")]
    seconds: Option<f64>,
    /// Give up on a run that is still going after this many seconds
    #[arg(long, value_name = "S", conflicts_with = "seconds")]
    time_limit: Option<f64>,
    /// Leave the first seconds of every run out of the results
    #[arg(long, value_name = "S", default_value_t = 0.0)]
    discard: f64,
    /// Only use the part between two markers, for example 1-2
    #[arg(long, value_name = "FROM-TO")]
    trim: Option<String>,
    /// Regular expression that finds a throughput number in the program's output,
    /// for example "speed: ([0-9.]+)"
    #[arg(long, value_name = "REGEX")]
    throughput: Option<String>,
    /// Unit of that number
    #[arg(long, default_value = "", requires = "throughput")]
    unit: String,
    /// A smaller throughput number is the better one
    #[arg(long, requires = "throughput")]
    lower_is_better: bool,
    /// Count runs even if the program ends with an exit code other than 0
    #[arg(long)]
    any_exit_code: bool,
    /// JSON file with scripted input steps
    #[arg(long, value_name = "FILE")]
    input: Option<PathBuf>,
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("how").required(true))]
pub struct AddVariant {
    workload: String,
    name: String,
    /// Any shell command line
    #[arg(long, group = "how", value_name = "LINE")]
    command: Option<String>,
    /// A program to start directly. Arguments go after `--`
    #[arg(long, group = "how", value_name = "PATH")]
    exe: Option<String>,
    /// A Steam app id. Also needs --process
    #[arg(long, group = "how", value_name = "APP_ID", requires = "process")]
    steam: Option<u32>,
    /// A Windows program to start with Proton through umu-run (Linux)
    #[arg(long, group = "how", value_name = "EXE")]
    umu: Option<String>,
    /// A Windows program to start with Wine (Linux)
    #[arg(long, group = "how", value_name = "EXE")]
    wine: Option<String>,
    /// Measure a program that is already running, by process name
    #[arg(long, group = "how", value_name = "PROCESS")]
    attach: Option<String>,
    /// The game's process name, for --steam
    #[arg(long, value_name = "NAME")]
    process: Option<String>,
    /// Proton folder or name such as GE-Proton, for --umu
    #[arg(long, value_name = "PROTON", requires = "umu")]
    proton: Option<String>,
    /// umu game id such as umu-1091370
    #[arg(long, value_name = "ID", requires = "umu")]
    game_id: Option<String>,
    /// Wine prefix, for --umu and --wine
    #[arg(long, value_name = "FOLDER")]
    prefix: Option<String>,
    /// Folder to start in
    #[arg(long, value_name = "FOLDER")]
    cwd: Option<String>,
    /// Environment variable, can be repeated
    #[arg(long = "env", value_name = "NAME=VALUE")]
    env: Vec<String>,
    /// Version of the tested software, for following progress over time
    #[arg(long, value_name = "VERSION")]
    software_version: Option<String>,
    /// Arguments for the program
    #[arg(last = true)]
    args: Vec<String>,
}

pub fn run(store: &Store, command: WorkloadCommand) -> Result<()> {
    match command {
        WorkloadCommand::List => list(store),
        WorkloadCommand::Add(args) => add(store, args),
        WorkloadCommand::AddVariant(args) => add_variant(store, args),
        WorkloadCommand::Show { workload } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&find(store, &workload)?)?
            );
            Ok(())
        }
        WorkloadCommand::Load { file } => {
            let text = fs::read_to_string(&file)
                .with_context(|| format!("could not read {}", file.display()))?;
            let workload: Workload = serde_json::from_str(&text).context("not a workload file")?;
            store
                .save_workload(&workload)
                .map_err(anyhow::Error::from_boxed)?;
            println!("Saved \"{}\".", workload.name);
            Ok(())
        }
        WorkloadCommand::Remove { workload } => {
            let workload = find(store, &workload)?;
            store
                .delete_workload(&workload.id)
                .map_err(anyhow::Error::from_boxed)?;
            println!(
                "Removed \"{}\". Its results are still in the history.",
                workload.name
            );
            Ok(())
        }
        WorkloadCommand::RemoveVariant { workload, variant } => {
            let mut workload = find(store, &workload)?;
            let id = pick(&workload, &variant)?.id.clone();
            workload.variants.retain(|v| v.id != id);
            store
                .save_workload(&workload)
                .map_err(anyhow::Error::from_boxed)?;
            println!("Removed the variant \"{variant}\".");
            Ok(())
        }
    }
}

pub fn find(store: &Store, key: &str) -> Result<Workload> {
    store
        .workload(key)
        .map_err(anyhow::Error::from_boxed)?
        .with_context(|| {
            format!("There is no workload called \"{key}\". See: testing-bench workload list")
        })
}

pub fn pick<'a>(workload: &'a Workload, key: &str) -> Result<&'a Variant> {
    workload.variant(key).with_context(|| {
        let names: Vec<_> = workload.variants.iter().map(|v| v.name.as_str()).collect();
        format!(
            "\"{}\" has no variant \"{key}\". It has: {}",
            workload.name,
            names.join(", ")
        )
    })
}

fn list(store: &Store) -> Result<()> {
    let workloads = store.workloads().map_err(anyhow::Error::from_boxed)?;
    if workloads.is_empty() {
        println!("No workloads yet. Add one with: testing-bench workload add NAME");
    }
    for workload in workloads {
        println!("{}{}", workload.name, note(&workload.note));
        for variant in &workload.variants {
            let here = if variant.launch.runs_on(Os::current()) {
                ""
            } else {
                "  [Linux only]"
            };
            println!(
                "    {:<24} {}{here}",
                variant.name,
                variant.launch.describe()
            );
        }
    }
    Ok(())
}

fn note(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("  ({text})")
    }
}

fn add(store: &Store, args: AddWorkload) -> Result<()> {
    if store
        .workload(&args.name)
        .map_err(anyhow::Error::from_boxed)?
        .is_some()
    {
        bail!("There is already a workload called \"{}\"", args.name);
    }
    let kind = if args.frames {
        WorkloadKind::Game
    } else {
        WorkloadKind::App
    };
    let mut workload = Workload::new(args.name, kind);
    workload.note = args.note;
    workload.stop = match args.seconds {
        Some(seconds) => StopCondition::Duration { seconds },
        None => StopCondition::ProcessExit {
            max_s: args.time_limit,
        },
    };
    workload.discard_first_s = args.discard;
    workload.any_exit_code = args.any_exit_code;
    workload.trim = args.trim.as_deref().map(trim).transpose()?;
    if let Some(pattern) = args.throughput {
        tb_core::stats::throughput(&pattern, "")
            .context("The --throughput pattern is not valid")?;
        workload.throughput = Some(ThroughputRule {
            pattern,
            unit: args.unit,
            higher_is_better: !args.lower_is_better,
        });
    }
    if let Some(file) = args.input {
        let text = fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        workload.input_script = serde_json::from_str::<Vec<InputStep>>(&text)
            .with_context(|| format!("{} is not a list of input steps", file.display()))?;
    }
    store
        .save_workload(&workload)
        .map_err(anyhow::Error::from_boxed)?;
    println!(
        "Added \"{}\". Now add its variants: testing-bench workload add-variant",
        workload.name
    );
    Ok(())
}

pub fn trim(text: &str) -> Result<MarkerTrim> {
    let parsed = text.split_once('-').and_then(|(from, to)| {
        Some(MarkerTrim {
            from: from.trim().parse().ok()?,
            to: to.trim().parse().ok()?,
        })
    });
    parsed
        .filter(|trim| trim.from >= 1 && trim.to > trim.from)
        .with_context(|| format!("\"{text}\" is not a pair of markers such as 1-2"))
}

fn add_variant(store: &Store, args: AddVariant) -> Result<()> {
    let mut workload = find(store, &args.workload)?;
    if workload
        .variants
        .iter()
        .any(|v| v.name.eq_ignore_ascii_case(&args.name))
    {
        bail!(
            "\"{}\" already has a variant called \"{}\"",
            workload.name,
            args.name
        );
    }
    let launch = if let Some(line) = args.command {
        LaunchSpec::Command {
            line,
            cwd: args.cwd,
        }
    } else if let Some(path) = args.exe {
        LaunchSpec::Exe {
            path,
            args: args.args,
            cwd: args.cwd,
        }
    } else if let (Some(app_id), Some(process_name)) = (args.steam, args.process) {
        LaunchSpec::Steam {
            app_id,
            process_name,
            args: args.args,
        }
    } else if let Some(exe) = args.umu {
        LaunchSpec::Umu {
            exe,
            args: args.args,
            proton_path: args.proton,
            prefix: args.prefix,
            game_id: args.game_id,
        }
    } else if let Some(exe) = args.wine {
        LaunchSpec::Wine {
            exe,
            args: args.args,
            prefix: args.prefix,
            wine_bin: None,
        }
    } else if let Some(process_name) = args.attach {
        LaunchSpec::Attach { process_name }
    } else {
        bail!("say how to start the variant, for example with --command or --exe");
    };
    let mut variant = Variant::new(args.name, launch);
    variant.software_version = args.software_version;
    for pair in args.env {
        let (name, value) = pair
            .split_once('=')
            .with_context(|| format!("\"{pair}\" is not NAME=VALUE"))?;
        variant.env.insert(name.into(), value.into());
    }
    println!("Added \"{}\" to \"{}\".", variant.name, workload.name);
    workload.variants.push(variant);
    store
        .save_workload(&workload)
        .map_err(anyhow::Error::from_boxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_needs_two_increasing_markers() {
        assert_eq!(trim("1-2").unwrap(), MarkerTrim { from: 1, to: 2 });
        for bad in ["2-1", "0-1", "1", "a-b"] {
            assert!(trim(bad).is_err(), "{bad}");
        }
    }
}
