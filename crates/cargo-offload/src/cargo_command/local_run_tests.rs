use super::*;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn local_command(run: &LocalRun) -> Vec<String> {
    let command = run.command();
    let mut words = vec![command.get_program().to_string_lossy().into_owned()];
    words.extend(
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    words
}

#[test]
fn run_splits_at_the_first_double_dash() {
    for subcommand in ["run", "r"] {
        let run = LocalRun::split(&args(&[
            subcommand,
            "--release",
            "-p",
            "app",
            "--",
            "serve",
            "--",
            "-x",
        ]))
        .expect("run");
        assert_eq!(
            run.remote_args(),
            args(&["build", "--release", "-p", "app"])
        );
        assert_eq!(
            local_command(&run),
            [
                "cargo",
                "run",
                "--release",
                "-p",
                "app",
                "--",
                "serve",
                "--",
                "-x"
            ]
        );
    }
}

#[test]
fn run_without_program_arguments_passes_no_double_dash() {
    let run = LocalRun::split(&args(&["run", "--bin", "app"])).expect("run");
    assert_eq!(run.remote_args(), args(&["build", "--bin", "app"]));
    assert_eq!(local_command(&run), ["cargo", "run", "--bin", "app"]);

    let run = LocalRun::split(&args(&["run", "--"])).expect("run");
    assert_eq!(run.remote_args(), args(&["build"]));
    assert_eq!(local_command(&run), ["cargo", "run", "--"]);
}

#[test]
fn other_subcommands_are_no_local_run() {
    for other in [&["build"][..], &["test", "run"], &["runner"], &[]] {
        assert_eq!(LocalRun::split(&args(other)), None, "{other:?}");
    }
}
