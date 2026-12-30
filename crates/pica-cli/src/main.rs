mod cli;
mod commands;
mod context;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, Commands, ServeArgs, WebArgs};
use crate::commands::server_cmd::{RestartMode, RestartPlan};
use crate::context::{ChildExitCode, CliEnv};

enum DispatchOutcome {
    Done,
    Restart(RestartPlan),
}

fn main() -> ExitCode {
    init_tracing();
    let mut cli = Cli::parse();

    loop {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("error: failed to initialize async runtime: {err}");
                return ExitCode::FAILURE;
            }
        };

        let result = rt.block_on(dispatch(cli));
        // Explicitly drop the runtime before exec / restart so sockets, SQLite handles,
        // and plugin child workers are cleanly shut down and released.
        drop(rt);

        match result {
            Ok(DispatchOutcome::Done) => return ExitCode::SUCCESS,
            Ok(DispatchOutcome::Restart(plan)) => {
                eprintln!("pica: restarting server...");
                #[cfg(unix)]
                if let Err(err) = try_exec_restart(&plan) {
                    eprintln!(
                        "pica: warning: in-place exec failed ({err}); falling back to in-process restart"
                    );
                }
                cli = Cli {
                    command: match plan.mode {
                        RestartMode::Serve => Commands::Serve(ServeArgs {
                            host: plan.host_override,
                            port: plan.port_override,
                        }),
                        RestartMode::Web => Commands::Web(WebArgs {
                            host: plan.host_override,
                            port: plan.port_override,
                            no_open: true,
                        }),
                    },
                };
            }
            Err(err) => {
                if let Some(exit) = err.downcast_ref::<ChildExitCode>() {
                    let code = exit.0.clamp(1, 255) as u8;
                    return ExitCode::from(code);
                }
                eprintln!("error: {err:#}");
                return ExitCode::FAILURE;
            }
        }
    }
}

#[cfg(unix)]
fn try_exec_restart(plan: &RestartPlan) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;

    let raw_exe = std::env::current_exe()?;
    let exe = resolve_restart_executable(raw_exe);
    let mut cmd = std::process::Command::new(exe);
    cmd.args(plan.to_args()).env("PICA_RESTARTED", "1");
    Err(cmd.exec())
}

#[cfg(unix)]
fn resolve_restart_executable(raw: PathBuf) -> PathBuf {
    // On Linux, if the binary was replaced on disk while running, `/proc/self/exe`
    // may carry a trailing " (deleted)" suffix; strip it when the replacement exists.
    if let Some(s) = raw.to_str() {
        if let Some(stripped) = s.strip_suffix(" (deleted)") {
            let candidate = PathBuf::from(stripped);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    raw
}

fn init_tracing() {
    let filter = EnvFilter::try_from_env("PICA_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

async fn dispatch(cli: Cli) -> anyhow::Result<DispatchOutcome> {
    match cli.command {
        Commands::Provider {
            command: cli::ProviderCommand::Presets,
        } => {
            commands::provider_cmd::cmd_provider_presets()?;
            Ok(DispatchOutcome::Done)
        }
        other => {
            let env = CliEnv::from_env()?;
            match other {
                Commands::Serve(args) => {
                    match commands::server_cmd::cmd_serve(&env, args.host, args.port).await? {
                        Some(plan) => Ok(DispatchOutcome::Restart(plan)),
                        None => Ok(DispatchOutcome::Done),
                    }
                }
                Commands::Web(args) => {
                    match commands::server_cmd::cmd_web(&env, args.host, args.port, args.no_open)
                        .await?
                    {
                        Some(plan) => Ok(DispatchOutcome::Restart(plan)),
                        None => Ok(DispatchOutcome::Done),
                    }
                }
                other_cmd => {
                    dispatch_non_server(&env, other_cmd).await?;
                    Ok(DispatchOutcome::Done)
                }
            }
        }
    }
}

async fn dispatch_non_server(env: &CliEnv, command: Commands) -> anyhow::Result<()> {
    match command {
        Commands::Serve(_)
        | Commands::Web(_)
        | Commands::Provider {
            command: cli::ProviderCommand::Presets,
        } => unreachable!("handled in dispatch"),
        Commands::Status(args) => commands::daemon_cmd::cmd_status(env, args).await,
        Commands::Reload(args) => commands::daemon_cmd::cmd_reload(env, args).await,
        Commands::Provider { command } => match command {
            cli::ProviderCommand::Presets => unreachable!("handled above"),
            cli::ProviderCommand::Ls => commands::provider_cmd::cmd_provider_ls(env),
            cli::ProviderCommand::Add(args) => commands::provider_cmd::cmd_provider_add(env, args),
            cli::ProviderCommand::Rm { id } => commands::provider_cmd::cmd_provider_rm(env, &id),
            cli::ProviderCommand::Test { id, key_ref } => {
                commands::provider_cmd::cmd_provider_test(env, &id, key_ref.as_deref()).await
            }
            cli::ProviderCommand::FetchModels { id } => {
                commands::provider_cmd::cmd_provider_fetch_models(env, &id).await
            }
            cli::ProviderCommand::Key { command } => match command {
                cli::ProviderKeyCommand::Ls { provider_id } => {
                    commands::provider_cmd::cmd_provider_key_ls(env, &provider_id)
                }
                cli::ProviderKeyCommand::Add(args) => {
                    commands::provider_cmd::cmd_provider_key_add(env, args)
                }
                cli::ProviderKeyCommand::Rm {
                    provider_id,
                    key_ref,
                } => commands::provider_cmd::cmd_provider_key_rm(env, &provider_id, &key_ref),
            },
            cli::ProviderCommand::KeyProxy(args) => {
                commands::provider_cmd::cmd_provider_key_proxy(env, args)
            }
            cli::ProviderCommand::KeyToggle(args) => {
                commands::provider_cmd::cmd_provider_key_toggle(env, args)
            }
        },
        Commands::Group { command } => match command {
            cli::GroupCommand::Ls => commands::group_cmd::cmd_group_ls(env),
            cli::GroupCommand::Add(args) => commands::group_cmd::cmd_group_add(env, args),
            cli::GroupCommand::Rm { id } => commands::group_cmd::cmd_group_rm(env, &id),
        },
        Commands::Agent { command } => match command {
            cli::AgentCommand::Ls => commands::agent_cmd::cmd_agent_ls(env),
            cli::AgentCommand::Use {
                agent_id,
                model_ref,
            } => commands::agent_cmd::cmd_agent_use(env, &agent_id, &model_ref),
            cli::AgentCommand::Disconnect { agent_id } => {
                commands::agent_cmd::cmd_agent_disconnect(env, &agent_id)
            }
        },
        Commands::Agy { command } => match command {
            cli::AgyCommand::Run { args } => commands::agent_cmd::cmd_agy_run(env, &args).await,
            cli::AgyCommand::Env => commands::agent_cmd::cmd_agy_env(env),
        },
        Commands::Profile { command } => match command {
            cli::ProfileCommand::Ls => commands::profile_cmd::cmd_profile_ls(env),
            cli::ProfileCommand::Save { name } => commands::profile_cmd::cmd_profile_save(env, &name),
            cli::ProfileCommand::Use { name } => commands::profile_cmd::cmd_profile_use(env, &name),
            cli::ProfileCommand::Rm { name } => commands::profile_cmd::cmd_profile_rm(env, &name),
        },
        Commands::Redact { command } => match command {
            cli::RedactCommand::Status => commands::redact_cmd::cmd_redact_status(env),
            cli::RedactCommand::On { mode } => commands::redact_cmd::cmd_redact_on(env, mode),
            cli::RedactCommand::Off => commands::redact_cmd::cmd_redact_off(env),
            cli::RedactCommand::Test { text } => commands::redact_cmd::cmd_redact_test(env, &text),
        },
        Commands::Usage(args) => commands::usage_cmd::cmd_usage(env, args),
        Commands::Quota => commands::usage_cmd::cmd_quota(env),
        Commands::Quotas(args) => commands::quotas_cmd::cmd_quotas(env, args).await,
        Commands::Key { command } => match command {
            cli::KeyCommand::Local => commands::key_cmd::cmd_key_local(env),
            cli::KeyCommand::RotateLocal => commands::key_cmd::cmd_key_rotate_local(env).await,
            cli::KeyCommand::Ls => commands::key_cmd::cmd_key_ls(env),
            cli::KeyCommand::Create(args) => commands::key_cmd::cmd_key_create(env, args),
            cli::KeyCommand::Edit(args) => commands::key_cmd::cmd_key_edit(env, args),
            cli::KeyCommand::Rotate { id } => commands::key_cmd::cmd_key_rotate(env, &id),
            cli::KeyCommand::Enable { id } => commands::key_cmd::cmd_key_set_enabled(env, &id, true),
            cli::KeyCommand::Disable { id } => {
                commands::key_cmd::cmd_key_set_enabled(env, &id, false)
            }
            cli::KeyCommand::Rm { id } => commands::key_cmd::cmd_key_rm(env, &id),
        },
        Commands::Plugin { command } => match command {
            cli::PluginCommand::Ls => commands::plugin_cmd::cmd_plugin_ls(env),
            cli::PluginCommand::Add(args) => commands::plugin_cmd::cmd_plugin_add(env, args),
            cli::PluginCommand::Enable { id } => {
                commands::plugin_cmd::cmd_plugin_set_enabled(env, &id, true)
            }
            cli::PluginCommand::Disable { id } => {
                commands::plugin_cmd::cmd_plugin_set_enabled(env, &id, false)
            }
            cli::PluginCommand::Rm { id } => commands::plugin_cmd::cmd_plugin_rm(env, &id),
            cli::PluginCommand::Login {
                id,
                api_key,
                code,
                method_index,
                site,
            } => {
                commands::plugin_cmd::cmd_plugin_login(
                    env,
                    &id,
                    api_key.as_deref(),
                    code.as_deref(),
                    method_index,
                    site.as_deref(),
                )
                .await
            }
            cli::PluginCommand::Probe { id } => commands::plugin_cmd::cmd_plugin_probe(env, &id).await,
            cli::PluginCommand::Models { id } => {
                commands::plugin_cmd::cmd_plugin_models(env, &id).await
            }
            cli::PluginCommand::Quota { id } => commands::plugin_cmd::cmd_plugin_quota(env, &id).await,
        },
        Commands::Config { command } => match command {
            cli::ConfigCommand::Export(args) => commands::config_cmd::cmd_config_export(env, args),
            cli::ConfigCommand::Import(args) => commands::config_cmd::cmd_config_import(env, args),
        },
        Commands::Doctor => commands::doctor_cmd::cmd_doctor(env).await,
    }
}
