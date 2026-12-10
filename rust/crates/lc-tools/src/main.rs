mod args;
mod fleurs;
mod matrix;
mod measure;
mod runtime;
mod trace;

fn main() -> std::process::ExitCode {
    lc_ort::suppress_error_dialogs();
    match std::panic::catch_unwind(run) {
        Ok(Ok(true)) => std::process::ExitCode::SUCCESS,
        Ok(Ok(false)) | Err(_) => std::process::ExitCode::FAILURE,
        Ok(Err(error)) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

fn run() -> CliResult<bool> {
    let Some((settings, command)) = args::parse()? else {
        return Ok(true);
    };
    match command {
        args::Action::Transcribe {
            input,
            language,
            file,
        } => {
            runtime::transcribe(&settings, &input, &language, file)?;
            Ok(true)
        }
        args::Action::Dump { scenario, out } => runtime::dump(&settings, &scenario, &out),
        args::Action::Matrix {
            filter,
            out,
            m2_budget,
        } => matrix::run(&settings, &filter, &out, m2_budget),
        args::Action::Measure { case } => {
            measure::run(&settings, case)?;
            Ok(true)
        }
        args::Action::Fleurs { corpus, out } => {
            fleurs::run(&settings, corpus.as_deref(), &out)?;
            Ok(true)
        }
    }
}
