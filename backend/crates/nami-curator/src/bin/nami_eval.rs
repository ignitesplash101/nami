use std::process::ExitCode;

use nami_curator::eval::{
    eval_usage_text, format_completion_study_markdown, format_engine_replay_markdown,
    parse_eval_cli_args, run_completion_study, run_engine_replay, EvalCommand,
};
use nami_data::YahooMarketData;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_eval_cli_args(&args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}\n\n{}", eval_usage_text());
            return ExitCode::from(2);
        }
    };

    if matches!(cmd, EvalCommand::Help) {
        print!("{}", eval_usage_text());
        return ExitCode::SUCCESS;
    }

    let market = match YahooMarketData::new(None) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("error: failed to initialize market data client: {err}");
            return ExitCode::FAILURE;
        }
    };

    match cmd {
        EvalCommand::EngineReplay(cfg) => match run_engine_replay(&cfg, &market).await {
            Ok(report) => {
                if cfg.json {
                    match serde_json::to_string_pretty(&report) {
                        Ok(s) => println!("{s}"),
                        Err(e) => {
                            eprintln!("error: JSON serialization failed: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    print!("{}", format_engine_replay_markdown(&report));
                }
                exit_code(report.evaluated_pairs)
            }
            Err(err) => {
                eprintln!("error: engine-replay failed: {err}");
                ExitCode::FAILURE
            }
        },
        EvalCommand::CompletionStudy(cfg) => match run_completion_study(&cfg, &market).await {
            Ok(report) => {
                if cfg.json {
                    match serde_json::to_string_pretty(&report) {
                        Ok(s) => println!("{s}"),
                        Err(e) => {
                            eprintln!("error: JSON serialization failed: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    print!("{}", format_completion_study_markdown(&report));
                }
                exit_code(report.evaluated_events)
            }
            Err(err) => {
                eprintln!("error: completion-study failed: {err}");
                ExitCode::FAILURE
            }
        },
        EvalCommand::Help => ExitCode::SUCCESS,
    }
}

fn exit_code(evaluated: usize) -> ExitCode {
    if evaluated > 0 {
        ExitCode::SUCCESS
    } else {
        eprintln!("error: nothing could be evaluated; see the skipped reasons");
        ExitCode::FAILURE
    }
}
