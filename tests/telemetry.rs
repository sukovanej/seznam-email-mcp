use seznam_email_mcp::telemetry::Signals;

fn signals(vars: &[(&str, &str)]) -> Signals {
    Signals::from_env(|name| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| (*v).to_string())
    })
}

const BOTH: Signals = Signals {
    traces: true,
    metrics: true,
};
const NONE: Signals = Signals {
    traces: false,
    metrics: false,
};

#[test]
fn off_without_an_endpoint() {
    assert_eq!(signals(&[]), NONE);
    assert_eq!(signals(&[("OTEL_EXPORTER_OTLP_ENDPOINT", " ")]), NONE);
    assert_eq!(signals(&[("OTEL_SERVICE_NAME", "mail")]), NONE);
}

#[test]
fn shared_endpoint_turns_on_both() {
    assert_eq!(
        signals(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318")]),
        BOTH
    );
}

#[test]
fn signal_endpoints_turn_on_one_each() {
    assert_eq!(
        signals(&[(
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "http://c:4318/v1/traces"
        )]),
        Signals {
            traces: true,
            metrics: false
        }
    );
    assert_eq!(
        signals(&[(
            "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
            "http://c:4318/v1/metrics"
        )]),
        Signals {
            traces: false,
            metrics: true
        }
    );
}

#[test]
fn exporter_none_turns_a_signal_off() {
    let endpoint = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318");
    assert_eq!(
        signals(&[endpoint, ("OTEL_METRICS_EXPORTER", "none")]),
        Signals {
            traces: true,
            metrics: false
        }
    );
    assert_eq!(
        signals(&[endpoint, ("OTEL_TRACES_EXPORTER", "NONE")]),
        Signals {
            traces: false,
            metrics: true
        }
    );
    assert_eq!(signals(&[endpoint, ("OTEL_TRACES_EXPORTER", "otlp")]), BOTH);
}

#[test]
fn sdk_disabled_wins() {
    let endpoint = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318");
    assert_eq!(signals(&[endpoint, ("OTEL_SDK_DISABLED", "true")]), NONE);
    assert_eq!(signals(&[endpoint, ("OTEL_SDK_DISABLED", "false")]), BOTH);
}
