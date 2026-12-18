//! Network dependency diagnostics can contain proxy credentials and signed URLs.
use log::{Log, Metadata, Record, SetLoggerError};

struct RedactedLogger(env_logger::Logger);

fn sensitive_target(target: &str) -> bool {
    [
        "reqwest",
        "hyper",
        "hyper_util",
        "hyper_rustls",
        "rustls",
        "tokio_rustls",
    ]
    .iter()
    .any(|module| {
        target == *module
            || target
                .strip_prefix(module)
                .is_some_and(|rest| rest.starts_with("::"))
    })
}

impl Log for RedactedLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        !sensitive_target(metadata.target()) && self.0.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0.log(record);
        }
    }

    fn flush(&self) {
        self.0.flush();
    }
}

pub(crate) fn init() -> Result<(), SetLoggerError> {
    let logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).build();
    let level = logger.filter();
    log::set_boxed_logger(Box::new(RedactedLogger(logger)))?;
    log::set_max_level(level);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_secrets_stay_disabled_even_with_specific_trace_filter() {
        let logger = RedactedLogger(
            env_logger::Builder::new()
                .parse_filters("trace,reqwest::connect=trace,hyper_util::client=trace")
                .build(),
        );
        for target in [
            "reqwest::connect",
            "hyper_util::client",
            "hyper::proto::h1",
            "hyper_rustls::connector",
            "rustls::client",
            "tokio_rustls",
            "reqwest",
        ] {
            assert!(
                !logger.enabled(
                    &Metadata::builder()
                        .target(target)
                        .level(log::Level::Trace)
                        .build()
                )
            );
        }
        assert!(
            logger.enabled(
                &Metadata::builder()
                    .target("volna::outbound")
                    .level(log::Level::Trace)
                    .build()
            )
        );
    }
}
