use crate::{
    Intent, PolarLicenseConfig,
    protocol::{self, Decision},
};
use reqwest::{
    Client, ClientBuilder, RequestBuilder,
    header::{ACCEPT, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER},
};
use software_licensing::{
    Activation, ErrorCode, Failure, MutationOutcome, Operation, ProviderReply, Validation,
};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::{
    future::{Future, pending},
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, sleep_until};

const POLAR_VERSION: HeaderName = HeaderName::from_static("polar-version");

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestProgress {
    pub(crate) attempts: std::sync::atomic::AtomicUsize,
    pub(crate) body_wait: tokio::sync::Notify,
    pub(crate) retry_wait: tokio::sync::Notify,
}

/// Reusable asynchronous provider with fixed HTTPS License API endpoints.
///
/// This type owns no runtime and starts no per-operation tasks. Each execution
/// runs inside its caller's future. Dropping that future cancels local requests
/// and sleeps; the server might already have applied an activation/deactivation.
/// Clones share the same validated configuration and client.
#[derive(Clone)]
pub struct PolarLicenseProvider {
    shared: Arc<ProviderState>,
    #[cfg(test)]
    test_endpoint: Option<String>,
    #[cfg(test)]
    pub(crate) test_wall_time: Option<SystemTime>,
    #[cfg(test)]
    pub(crate) test_progress: Option<std::sync::Arc<TestProgress>>,
}

struct ProviderState {
    configuration: PolarLicenseConfig,
    client: Client,
}

impl PolarLicenseProvider {
    /// Validates configuration and builds a client without making a request.
    pub fn new(configuration: PolarLicenseConfig) -> Result<Self, Failure> {
        Self::with_client(configuration, |builder| builder.https_only(true))
    }

    fn with_client(
        mut configuration: PolarLicenseConfig,
        configure: impl FnOnce(ClientBuilder) -> ClientBuilder,
    ) -> Result<Self, Failure> {
        configuration.activation_instance_name = configuration.validated_instance_name()?;
        let client = configure(client_builder())
            .build()
            .map_err(|_| transport_failure())?;
        Ok(Self {
            shared: Arc::new(ProviderState {
                configuration,
                client,
            }),
            #[cfg(test)]
            test_endpoint: None,
            #[cfg(test)]
            test_wall_time: None,
            #[cfg(test)]
            test_progress: None,
        })
    }

    /// Executes an intent within one total deadline, including body reads and
    /// retries. Transport errors are never replayed, including for validation.
    /// All failures, including provider rejections, use the `Err` channel.
    pub async fn execute(&self, intent: Intent) -> Result<ProviderReply, Failure> {
        self.execute_with_cancellation(intent, pending()).await
    }

    /// Stops local work when `cancelled` completes. A rejection already received
    /// wins cancellation during its retry wait; its status and retry advice survive.
    /// An interrupted unconfirmed mutation remains unknown. Dropping the returned
    /// future stops work without returning any outcome evidence.
    pub async fn execute_with_cancellation(
        &self,
        intent: Intent,
        cancelled: impl Future<Output = ()>,
    ) -> Result<ProviderReply, Failure> {
        let operation = intent.operation;
        let deadline = Instant::now()
            + Duration::from_secs_f64(self.shared.configuration.operation_timeout_seconds);
        // Each await has the total deadline applied below. An outer timeout would
        // discard a known rate-limit rejection while sleeping, or a confirmed
        // mutation response just received at its deadline.
        self.execute_until(intent, deadline, cancelled)
            .await
            .map_err(|mut failure| {
                if operation == Operation::Validate {
                    failure.mutation_outcome = None;
                } else if failure.mutation_outcome.is_none() {
                    failure.mutation_outcome = Some(failure.mutation_outcome());
                }
                failure
            })
    }

    pub async fn activate(&self, license_key: impl Into<String>) -> Result<Activation, Failure> {
        match self
            .execute(Intent {
                operation: Operation::Activate,
                license_key: Some(license_key.into()),
                activation: None,
            })
            .await?
        {
            ProviderReply::Activated { activation } => Ok(activation),
            _ => Err(unexpected_response()),
        }
    }

    pub async fn validate(&self, activation: Activation) -> Result<Validation, Failure> {
        match self
            .execute(Intent {
                operation: Operation::Validate,
                license_key: None,
                activation: Some(activation),
            })
            .await?
        {
            ProviderReply::Validated { validation } => Ok(validation),
            _ => Err(unexpected_response()),
        }
    }

    pub async fn deactivate(&self, activation: Activation) -> Result<(), Failure> {
        match self
            .execute(Intent {
                operation: Operation::Deactivate,
                license_key: None,
                activation: Some(activation),
            })
            .await?
        {
            ProviderReply::Deactivated => Ok(()),
            _ => Err(unexpected_response()),
        }
    }

    async fn execute_until(
        &self,
        intent: Intent,
        deadline: Instant,
        cancelled: impl Future<Output = ()>,
    ) -> Result<ProviderReply, Failure> {
        tokio::pin!(cancelled);
        let config = &self.shared.configuration;
        let (prepared, body) = protocol::request(config, intent)?;
        let origin = config.environment.origin();
        #[cfg(test)]
        let origin = self.test_endpoint.as_deref().unwrap_or(origin);
        let request = self.shared.client.post(prepared.url(origin)).body(body);

        let mut last_rejection = None;
        let mut attempt = 1;
        loop {
            // A ready response can win over the deadline in the same poll.
            // Check before sending so an expired retry never starts extra work.
            if Instant::now() >= deadline {
                return Err(last_rejection.unwrap_or_else(|| {
                    let mut failure = transport_failure();
                    failure.mutation_outcome = Some(MutationOutcome::NotApplied);
                    failure
                }));
            }
            let request_deadline = deadline
                .min(Instant::now() + Duration::from_secs_f64(config.request_timeout_seconds));
            let response = self
                .send(
                    &request,
                    request_deadline,
                    cancelled.as_mut(),
                    last_rejection,
                )
                .await?;
            let now = SystemTime::now();
            #[cfg(test)]
            let now = self.test_wall_time.unwrap_or(now);
            let (delay, rejection) =
                match protocol::respond(config, &prepared, response, attempt, utc_time(now)) {
                    Decision::Complete(result) => return result,
                    Decision::Retry { delay, rejection } => (delay, rejection),
                };
            let wake = Instant::now() + Duration::from_secs_f64(delay);
            if wake >= deadline {
                return Err(rejection);
            }
            #[cfg(test)]
            if let Some(progress) = &self.test_progress {
                progress.retry_wait.notify_one();
            }
            tokio::select! {
                biased;
                _ = &mut cancelled => return Err(rejection),
                _ = sleep_until(wake) => {},
            }
            last_rejection = Some(rejection);
            attempt += 1;
        }
    }

    async fn send(
        &self,
        request: &RequestBuilder,
        deadline: Instant,
        mut cancelled: Pin<&mut impl Future<Output = ()>>,
        last_rejection: Option<Failure>,
    ) -> Result<protocol::HttpResponse, Failure> {
        // The same attempt deadline covers sending, headers, and body reads.
        // Poll ready responses before the deadline so available evidence wins.
        // Observe the deadline even if polling I/O spent the cooperative budget.
        let timeout = tokio::task::coop::unconstrained(sleep_until(deadline));
        tokio::pin!(timeout);
        let mut entered = false;
        let mut response = tokio::select! {
            biased;
            _ = cancelled.as_mut() => return Err(if entered {
                cancelled_failure(MutationOutcome::Unknown)
            } else {
                last_rejection.unwrap_or_else(|| cancelled_failure(MutationOutcome::NotApplied))
            }),
            response = async {
                // Reqwest shares the buffered body when cloning the request for an attempt.
                let request = request.try_clone().ok_or_else(transport_failure)?;
                entered = true;
                #[cfg(test)]
                if let Some(progress) = &self.test_progress {
                    progress.attempts.fetch_add(1, Ordering::Relaxed);
                }
                request.send().await.map_err(|error| {
                    let mut failure = transport_failure();
                    if error.is_connect() {
                        failure.mutation_outcome = Some(MutationOutcome::NotApplied);
                    }
                    failure
                })
            } => response?,
            _ = &mut timeout => return Err(transport_failure()),
        };
        let status = response.status();
        let retry_after = response.headers_mut().remove(RETRY_AFTER);
        let versions = response.headers().get_all(POLAR_VERSION);
        let mut versions = versions.iter();
        let mut reply = protocol::HttpResponse {
            status,
            body: String::new(),
            retry_after,
            version_confirmed: versions.next().is_some_and(|v| v == protocol::API_VERSION)
                && versions.next().is_none(),
        };
        // These statuses already determine the stable rejection. Do not lose
        // known retry/outcome information while waiting for an irrelevant body.
        if reply.skip_body() {
            return Ok(reply);
        }
        #[cfg(test)]
        if let Some(progress) = &self.test_progress {
            progress.body_wait.notify_one();
        }
        let body = tokio::select! {
            biased;
            _ = cancelled.as_mut() => Err(cancelled_failure(MutationOutcome::Unknown)),
            result = response_body(response) => result,
            _ = &mut timeout => Err(transport_failure()),
        };
        // Retain the status and version even if the body cannot refine a 4xx.
        match body {
            Ok(body) => reply.body = body,
            Err(_) if status.is_client_error() => (),
            Err(failure) => return Err(failure),
        }
        Ok(reply)
    }

    // Only unit tests can choose an owned loopback fixture or bypass proxies.
    #[cfg(test)]
    pub(crate) fn for_test(
        configuration: PolarLicenseConfig,
        endpoint: String,
    ) -> Result<Self, Failure> {
        let mut provider = Self::with_client(configuration, ClientBuilder::no_proxy)?;
        provider.test_endpoint = Some(endpoint);
        Ok(provider)
    }
}

async fn response_body(mut response: reqwest::Response) -> Result<String, Failure> {
    if response
        .content_length()
        .is_some_and(|n| n > protocol::MAX_RESPONSE_BYTES as u64)
    {
        return Err(unexpected_response());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| transport_failure())? {
        if chunk.len() > protocol::MAX_RESPONSE_BYTES - bytes.len() {
            return Err(unexpected_response());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| unexpected_response())
}

fn cancelled_failure(outcome: MutationOutcome) -> Failure {
    let mut failure = Failure::new(ErrorCode::Cancelled);
    failure.mutation_outcome = Some(outcome);
    failure
}

fn client_builder() -> ClientBuilder {
    let json = HeaderValue::from_static("application/json");
    Client::builder()
        .default_headers(
            [
                (ACCEPT, json.clone()),
                (CONTENT_TYPE, json),
                (
                    POLAR_VERSION,
                    HeaderValue::from_static(protocol::API_VERSION),
                ),
            ]
            .into_iter()
            .collect(),
        )
        .tls_backend_native()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .connection_verbose(false)
    // No cookie store, alternate roots, insecure TLS or request/body logging.
    // Production retains reqwest's normal OS certificates and system proxies.
}

fn utc_time(now: SystemTime) -> f64 {
    match now.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64(),
        Err(error) => -error.duration().as_secs_f64(),
    }
}
fn transport_failure() -> Failure {
    Failure::new(ErrorCode::TransportFailure)
}
fn unexpected_response() -> Failure {
    Failure::new(ErrorCode::UnexpectedProviderResponse)
}
