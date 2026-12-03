use ora2doris::config::Config;
use ora2doris::run::{PlanError, run};

fn main() {
    let cfg = match Config::from_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", ora2doris::config::USAGE);
            std::process::exit(2);
        }
    };
    match run(&cfg) {
        Ok(report) => println!("{report}"),
        Err(e) => {
            if let Some(r) = e.downcast_ref::<ora2doris::run::Failed>() {
                println!("{}", r.report);
            }
            eprintln!("error: {e}");
            std::process::exit(if e.is::<PlanError>() { 3 } else { 1 });
        }
    }
}
