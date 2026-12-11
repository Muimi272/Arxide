(() => {
  "use strict";

  const panel = document.getElementById("ai-summary");
  if (!panel?.dataset.paper) return;

  const get = (id) => document.getElementById(`ai-${id}`);
  const status = get("status");
  const start = get("start");
  const resume = get("resume");
  const cancel = get("cancel");
  const history = get("history");
  const result = get("result");
  const editor = get("label-editor");
  const labels = get("labels");
  const saveLabels = get("save-labels");
  const preview = panel.dataset.preview === "true";
  const baseUrl = get("base-url");
  const apiKey = get("api-key");
  const model = get("model");
  const outputMode = get("output-mode");
  const topicNames = new Map(Array.from(labels?.options ?? [], (option) => [option.value, option.text]));
  const jobsPath = "/api/ai/jobs";
  const submitPath = preview ? "/api/ai/preview/advance" : jobsPath;
  const jobs = new Map();
  const active = new Set(["queued", "running", "retry_wait"]);
  const states = {
    queued: "Queued",
    running: "Running",
    retry_wait: "Waiting to retry",
    succeeded: "Summary ready",
    failed: "Failed",
    failed_invalid_credentials: "API key rejected",
    result_unknown: "Result unknown",
    cancelled: "Cancelled",
    config_changed: "Settings changed",
  };
  const sources = {
    full_text: "Full text",
    full_text_excerpt: "Full text excerpt",
    original_abstract: "Original abstract",
  };
  let current = null;
  let pending = null;
  let waitUntil = 0;
  let timer = 0;
  let busy = false;
  let autoAdvance = false;
  let pageActive = true;

  function announce(message) {
    if (status.textContent !== message) status.textContent = message;
  }

  function hasKey() {
    return !preview || Boolean(apiKey.value.trim());
  }

  function clearCredentials() {
    if (!preview) return;
    baseUrl.value = "";
    apiKey.value = "";
    model.value = "";
  }

  function updateControls() {
    const isActive = active.has(current?.status);
    const canSend = hasKey() && (!preview || window.isSecureContext);
    start.textContent = pending ? "Recover submission" : "Generate summary";
    start.disabled = busy || !canSend || (isActive && !pending);
    resume.hidden = !preview || !current?.next_attempt || Boolean(pending);
    resume.disabled = busy || !canSend || performance.now() < waitUntil;
    cancel.hidden = !isActive;
    cancel.disabled = busy;
    history.disabled = busy;
    if (saveLabels) saveLabels.disabled = busy;
  }

  function displayResult(reading) {
    result.replaceChildren();
    result.hidden = !reading;
    if (editor) editor.hidden = !reading;
    if (!reading) return;

    const heading = document.createElement("h3");
    heading.textContent = "Reading summary";
    const source = document.createElement("p");
    source.textContent = `${sources[reading.input_source]} · Version ${reading.paper_version} · ${reading.model}`;
    const fields = document.createElement("dl");
    const summary = reading.summary;
    const entries = [
      ["Summary", summary.tl_dr],
      ["Research question", summary.research_question],
      ["Method", summary.method],
      ["Key findings", summary.key_findings],
      ["Limitations", summary.limitations],
      ["Keywords", summary.keywords.join(", ")],
      ["Model topics", summary.labels.map((id) => topicNames.get(id) ?? id).join(", ")],
    ];
    if (reading.edited_labels) {
      entries.push(["Your topics", reading.edited_labels.map((id) => topicNames.get(id) ?? id).join(", ")]);
    }
    for (const [name, value] of entries) {
      const term = document.createElement("dt");
      const detail = document.createElement("dd");
      term.textContent = name;
      detail.textContent = value;
      fields.append(term, detail);
    }
    result.append(heading, source, fields);
    if (labels) {
      const selected = reading.edited_labels ?? summary.labels;
      for (const option of labels.options) option.selected = selected.includes(option.value);
    }
  }

  function selectJob(job, delay = job.retry_after ?? 0) {
    if (current?.job_id !== job.job_id || current.next_attempt !== job.next_attempt) waitUntil = 0;
    waitUntil = Math.max(waitUntil, performance.now() + delay * 1000);
    current = job;
    jobs.set(job.job_id, job);
    const options = Array.from(jobs.values(), (entry) => {
      const label = `Task ${entry.job_id} · Version ${entry.paper_version} · ${states[entry.status]}`;
      return new Option(label, entry.job_id, false, entry.job_id === job.job_id);
    });
    history.replaceChildren(...options);
    history.hidden = false;
    get("history-label").hidden = false;
    if (preview && job.next_attempt) outputMode.value = job.output_mode;

    let message = job.error?.message ?? `${states[job.status]}.`;
    if (job.status === "result_unknown") message += " Starting a new task may incur a duplicate charge.";
    if (preview && !hasKey() && job.next_attempt) message += " Enter an API key to continue.";
    announce(message);
    displayResult(job.result);
  }

  async function request(path, payload, key) {
    const options = { mode: "same-origin", credentials: "same-origin", redirect: "error", cache: "no-store" };
    if (payload !== undefined) {
      options.method = "POST";
      options.headers = { "Content-Type": "application/json", "X-CSRF-Token": panel.dataset.csrf };
      if (key) options.headers["Idempotency-Key"] = key;
      options.body = JSON.stringify(payload);
    }
    const response = await fetch(path, options);
    const body = await response.json();
    if (response.status === 500 || body.error?.code === "request_timeout") {
      throw new Error("Task status unavailable");
    }
    const retryAfter = Number(response.headers.get("Retry-After") ?? body.retry_after ?? 0);
    return { body, delay: Math.max(0, retryAfter) };
  }

  async function refresh(id = current?.job_id) {
    if (id) {
      const { body, delay } = await request(`${jobsPath}/${id}`);
      if (body.job_id) selectJob(body, delay);
      else receive({ body });
      return;
    }
    const { body } = await request(`${jobsPath}?paper_id=${encodeURIComponent(panel.dataset.paper)}`);
    if (!body.jobs) {
      receive({ body });
      return;
    }
    for (const job of body.jobs) jobs.set(job.job_id, job);
    if (body.jobs.length) selectJob(body.jobs[0]);
  }

  function receive({ body, delay }) {
    if (body.job_id) {
      selectJob(body, delay);
      return;
    }
    autoAdvance = false;
    const code = body.error?.code;
    if (code === "not_found" || code === "sign_in_required") current = null;
    if (!preview && code === "llm_skipped_no_key") {
      announce("Contact an administrator to configure AI reading.");
    } else {
      announce(body.error?.message ?? "The request could not be completed.");
    }
  }

  function schedule() {
    clearTimeout(timer);
    if (!pageActive || !active.has(current?.status)) return;
    if (!preview || current.status === "running") {
      timer = setTimeout(() => run(refresh), 1500);
      return;
    }
    const wait = Math.max(0, waitUntil - performance.now());
    if (autoAdvance && hasKey() && current.next_attempt && !pending) {
      timer = setTimeout(() => run(advance, true), wait);
    } else if (wait > 0) {
      timer = setTimeout(updateControls, wait);
    }
  }

  async function run(action, mutates = false) {
    if (busy || !pageActive) return;
    clearTimeout(timer);
    busy = true;
    updateControls();
    try {
      await action();
    } catch {
      autoAdvance = false;
      if (mutates) {
        try {
          await refresh(pending ? null : current?.job_id);
          if (pending) announce("The connection was interrupted. Recover the submission to check its state.");
        } catch {
          announce("The connection was interrupted. The task status is unavailable.");
        }
      } else {
        announce("The task status is temporarily unavailable.");
      }
    } finally {
      busy = false;
      updateControls();
      schedule();
    }
  }

  function credentialFields(mode) {
    return { base_url: baseUrl.value, api_key: apiKey.value, model: model.value, output_mode: mode };
  }

  async function submit() {
    if (!hasKey()) return;
    const wasPending = Boolean(pending);
    if (!pending) {
      const bytes = crypto.getRandomValues(new Uint8Array(16));
      const key = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
      pending = { key, mode: outputMode?.value };
    } else {
      await refresh(null);
    }
    const payload = { paper_id: panel.dataset.paper };
    if (preview) Object.assign(payload, credentialFields(pending.mode));
    autoAdvance = preview;
    announce(wasPending ? "Checking submission…" : "Submitting task…");
    const reply = await request(submitPath, payload, pending.key);
    pending = null;
    receive(reply);
  }

  async function advance() {
    if (!hasKey() || !current?.next_attempt || performance.now() < waitUntil) return;
    autoAdvance = true;
    announce("Running an attempt…");
    receive(await request(submitPath, {
      job_id: current.job_id,
      expected_attempt: current.next_attempt,
      ...credentialFields(current.output_mode),
    }));
  }

  start.addEventListener("click", () => run(submit, true));
  resume.addEventListener("click", () => run(advance, true));
  cancel.addEventListener("click", () => run(async () => {
    autoAdvance = false;
    receive(await request(`${jobsPath}/${current.job_id}/cancel`, {}));
  }, true));
  history.addEventListener("change", () => run(async () => {
    autoAdvance = false;
    const id = Number(history.value);
    selectJob(jobs.get(id));
    await refresh(id);
  }));
  saveLabels?.addEventListener("click", () => run(async () => {
    const selected = Array.from(labels.selectedOptions, (option) => option.value);
    const reply = await request(`${jobsPath}/${current.job_id}/labels`, { labels: selected });
    receive(reply);
    if (reply.body.result) announce("Topics saved.");
  }, true));

  if (preview) {
    for (const field of [baseUrl, apiKey, model, outputMode]) {
      field.addEventListener("input", () => {
        autoAdvance = false;
        if (!hasKey()) announce("Enter an API key to use AI reading.");
        updateControls();
        if (!busy) schedule();
      });
    }
    window.addEventListener("pageshow", (event) => {
      pageActive = true;
      clearCredentials();
      if (event.persisted) run(refresh);
      updateControls();
    });
    window.addEventListener("pagehide", () => {
      pageActive = false;
      autoAdvance = false;
      clearTimeout(timer);
      clearCredentials();
    });
    clearCredentials();
  }
  if (preview && !window.isSecureContext) announce("Open this page over HTTPS to use preview AI reading.");
  run(() => refresh(null));
})();
