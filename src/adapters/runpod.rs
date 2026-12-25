//! `Trainer` that runs the training image on `RunPod`, through the `RunPod` REST API and the
//! network volume.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use futures::TryStreamExt as _;
use object_store::ObjectMeta;
use object_store::ObjectStore;
use object_store::ObjectStoreExt as _;
use object_store::PutPayload;
use object_store::aws::AmazonS3Builder;
use object_store::path::Path as StorePath;
use serde_json::Value;
use serde_json::json;
use tokio::time;
use tokio::time::Instant;

use crate::RunPodConfig;
use crate::RunPodKeys;
use crate::domain::training::TrainingSet;
use crate::ports::Trainer;

/// The `RunPod` REST API.
const API: &str = "https://api.runpod.ai";

/// The longest time of one request, so that a stalled request returns to the deadline check.
const REQUEST: Duration = Duration::from_secs(30);

/// Trains with the `RunPod` handler of the training image.
pub struct RunPodTrainer {
    /// The HTTP client of all requests.
    client: reqwest::Client,
    /// The `RunPod` REST API.
    api: String,
    /// The serverless endpoint of the training image.
    endpoint_id: String,
    /// The API key.
    api_key: String,
    /// The network volume.
    store: Arc<dyn ObjectStore>,
    /// The folder of the System One model folders.
    dir: PathBuf,
    /// The time between two status requests.
    poll: Duration,
    /// The time after which the job is cancelled.
    timeout: Duration,
}

/// The volume folder of the run `run_id`.
fn folder(run_id: &str) -> StorePath {
    StorePath::from_iter(["jarvis", "runs", run_id])
}

impl RunPodTrainer {
    /// The trainer of the endpoint and the volume of `config`, with model folders in `dir`.
    ///
    /// # Errors
    ///
    /// The S3 settings are not valid, or the HTTP client cannot start.
    pub fn try_new(config: &RunPodConfig, keys: &RunPodKeys, dir: PathBuf) -> anyhow::Result<Self> {
        // Only production gets a request timeout: under the paused test clock it fires at once
        // while a real socket waits (`02-rules.md` section 6.2).
        let client = reqwest::Client::builder().timeout(REQUEST).build()?;
        let store = AmazonS3Builder::new()
            .with_endpoint(&config.s3_endpoint)
            .with_region(&config.s3_region)
            .with_bucket_name(&config.volume_id)
            .with_access_key_id(&keys.s3_key)
            .with_secret_access_key(&keys.s3_secret)
            .build()?;
        Ok(Self {
            client,
            api: API.to_owned(),
            endpoint_id: config.endpoint_id.clone(),
            api_key: keys.api_key.clone(),
            store: Arc::new(store),
            dir,
            poll: Duration::from_secs(config.poll_s),
            timeout: Duration::from_secs(config.timeout_min * 60),
        })
    }

    /// Sends a request to `<api>/v2/<endpoint_id>/<path>` with the API key and parses the reply.
    ///
    /// # Errors
    ///
    /// The request fails, or the reply has an error status or another form.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        let url = format!("{}/v2/{}/{path}", self.api, self.endpoint_id);
        let mut request = self.client.request(method, &url).bearer_auth(&self.api_key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        Ok(request.send().await?.error_for_status()?.json().await?)
    }

    /// Cancels the job `id`. A failed cancel only logs, because the run already has an error.
    async fn cancel(&self, id: &str) {
        let cancel = format!("cancel/{id}");
        if let Err(error) = self.send(reqwest::Method::POST, &cancel, None).await {
            tracing::warn!("cannot cancel RunPod job {id}: {error:#}");
        }
    }

    /// Waits until the job `id` completes.
    ///
    /// # Errors
    ///
    /// A request fails, or the job fails, is cancelled or times out.
    async fn wait(&self, id: &str) -> anyhow::Result<()> {
        let deadline = Instant::now() + self.timeout;
        loop {
            anyhow::ensure!(Instant::now() < deadline, "RunPod job {id} timed out");
            let status = format!("status/{id}");
            let status = self.send(reqwest::Method::GET, &status, None).await?;
            let error = status["error"].as_str().unwrap_or_default();
            match status["status"].as_str() {
                Some("COMPLETED") => return Ok(()),
                Some(end @ ("FAILED" | "CANCELLED" | "TIMED_OUT")) => {
                    anyhow::bail!("RunPod job {id} {end}: {error}")
                }
                _ => time::sleep(self.poll).await,
            }
        }
    }

    /// Copies each file under `model` on the volume into the new folder `out`. On an error,
    /// `out` does not change.
    ///
    /// # Errors
    ///
    /// `out` is a folder with files, or a file cannot be read or written.
    async fn download(&self, model: &StorePath, out: &Path) -> anyhow::Result<()> {
        fs::create_dir_all(&self.dir)?;
        // The temporary folder deletes itself on an error.
        let temporary = tempfile::tempdir_in(&self.dir)?;
        let objects: Vec<ObjectMeta> = self.store.list(Some(model)).try_collect().await?;
        for object in objects {
            let name = object.location.filename().context("no file name")?;
            let bytes = self.store.get(&object.location).await?.bytes().await?;
            fs::write(temporary.path().join(name), bytes)?;
        }
        fs::rename(temporary.path(), out)
            .with_context(|| format!("cannot create {}", out.display()))
    }

    /// Uploads `set`, runs the job of `run_id` and downloads its model files.
    ///
    /// # Errors
    ///
    /// The upload, a request, the job or the download fails.
    async fn run(&self, run_id: &str, set: &TrainingSet) -> anyhow::Result<PathBuf> {
        let data = PutPayload::from(serde_json::to_vec(set)?);
        self.store
            .put(&folder(run_id).join("train.json"), data)
            .await?;
        let input = json!({ "input": { "run_id": run_id } });
        let job: Value = self.send(reqwest::Method::POST, "run", Some(input)).await?;
        let id = job["id"].as_str().context("no job ID")?;
        if let Err(error) = self.wait(id).await {
            // The job can still run and write to the volume after the delete of `train`.
            self.cancel(id).await;
            return Err(error);
        }
        let out = self.dir.join(run_id);
        self.download(&folder(run_id).join("model"), &out).await?;
        Ok(out)
    }

    /// Deletes each object of the run `run_id` from the volume.
    ///
    /// # Errors
    ///
    /// The list or a delete fails.
    async fn delete(&self, run_id: &str) -> anyhow::Result<()> {
        let run = folder(run_id);
        let objects: Vec<ObjectMeta> = self.store.list(Some(&run)).try_collect().await?;
        for object in objects {
            self.store.delete(&object.location).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Trainer for RunPodTrainer {
    async fn train(&self, run_id: &str, set: &TrainingSet) -> anyhow::Result<PathBuf> {
        let result = self.run(run_id, set).await;
        // A left object costs only volume space, so it does not fail a trained run.
        if let Err(error) = self.delete(run_id).await {
            tracing::warn!("cannot delete run {run_id} from the RunPod volume: {error:#}");
        }
        result
    }
}
