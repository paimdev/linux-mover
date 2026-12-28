import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

interface Partition {
  name: string;
  path: string;
  size_bytes: number;
  fstype: string | null;
  label: string | null;
  uuid: string | null;
  partuuid: string | null;
  mountpoints: string[];
}

interface Disk {
  name: string;
  path: string;
  size_bytes: number;
  model: string | null;
  transport: string | null;
  partitions: Partition[];
}

interface BtrfsSubvolume {
  subvol_path: string;
  subvol_id: number;
  mountpoint: string;
  source_device: string;
  filesystem_uuid: string;
  mount_options: string[];
  filesystem_size_bytes: number;
  filesystem_used_bytes: number;
  filesystem_avail_bytes: number;
}

interface DiscoveryReport {
  disks: Disk[];
  btrfs_subvolumes: BtrfsSubvolume[];
}

interface SelectedSubvolume {
  subvol_path: string;
  mountpoint: string;
  mount_options: string[];
  estimated_bytes: number;
}

interface MigrationPlan {
  destination_disk_path: string;
  esp_size_bytes: number;
  selected_subvolumes: SelectedSubvolume[];
}

interface FitReport {
  total_selected_bytes: number;
  destination_capacity_bytes: number;
  usable_capacity_bytes: number;
  fits: boolean;
}

interface ProtectedDiskViolation {
  disk_path: string;
  reason: string;
}

interface ValidationReport {
  fit: FitReport;
  protected_disk_violation: ProtectedDiskViolation | null;
}

interface StepPreview {
  phase: string;
  description: string;
  commands: string[];
}

interface LogEvent {
  timestamp: string;
  level: "info" | "warn" | "error";
  phase: string;
  step_index: number;
  step_total: number;
  percent: number;
  message: string;
  commands: string[];
  dry_run: boolean;
}

interface ExecutionOutcome {
  log_path: string;
}

const STEPS = ["destination", "subvolumes", "review"] as const;
type StepName = (typeof STEPS)[number];

// Pre-checked by default: the OS + apps subvolumes. @home (personal
// files/games) and @tmp (ephemeral scratch space) are offered but not
// pre-selected.
const DEFAULT_SELECTED = new Set(["/@", "/@root", "/@srv", "/@cache", "/@log"]);

let currentStep: StepName = "destination";
let report: DiscoveryReport | null = null;
let selectedDestination: string | null = null;
let selectedSubvolumePaths = new Set<string>();
let subvolumeSizes = new Map<string, number>();
let currentPlan: MigrationPlan | null = null;
let currentPlanSafe = false;
let executing = false;
let busy = false;
// Resolves once every candidate subvolume's size has been measured. The
// subvolume step renders immediately without waiting for this — only the
// transition into the review step needs to await it, since building a plan
// requires every selected subvolume's size to already be known.
let sizesFetchPromise: Promise<void> | null = null;

function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex++;
  }
  return `${value.toFixed(unitIndex === 0 ? 0 : 1)} ${units[unitIndex]}`;
}

function setError(message: string) {
  document.querySelector<HTMLSpanElement>("#error-message")!.textContent = message;
}

function isProtected(disk: Disk): string | null {
  for (const partition of disk.partitions) {
    if (partition.mountpoints.includes("/")) return "backs the live / filesystem";
    if (partition.mountpoints.includes("/boot")) return "backs the live /boot filesystem";
  }
  return null;
}

function rootSubvolume(): BtrfsSubvolume | undefined {
  return report?.btrfs_subvolumes.find((s) => s.mountpoint === "/");
}

/** Only subvolumes sharing a filesystem with the current `/` are migration candidates. */
function candidateSubvolumes(): BtrfsSubvolume[] {
  const root = rootSubvolume();
  if (!report || !root) return [];
  return report.btrfs_subvolumes.filter((s) => s.filesystem_uuid === root.filesystem_uuid);
}

async function loadDiscovery() {
  report = await invoke<DiscoveryReport>("discover_system");
}

function renderDestinationStep() {
  const list = document.querySelector<HTMLDivElement>("#disk-list")!;
  list.innerHTML = "";
  if (!report) return;

  for (const disk of report.disks) {
    if (disk.partitions.length === 0 && disk.transport === null) continue; // skip zram etc.
    const blockedReason = isProtected(disk);
    const card = document.createElement("label");
    card.className = "card disk-card" + (blockedReason ? " disabled" : "");

    const input = document.createElement("input");
    input.type = "radio";
    input.name = "destination";
    input.value = disk.path;
    input.disabled = blockedReason !== null;
    input.checked = selectedDestination === disk.path;
    input.addEventListener("change", () => {
      selectedDestination = disk.path;
      setError("");
    });

    const label = document.createElement("div");
    label.innerHTML = `
      <strong>${disk.path}</strong> — ${disk.model ?? "unknown model"} (${disk.transport ?? "?"})<br>
      <span class="muted">${formatBytes(disk.size_bytes)}</span>
      ${blockedReason ? `<br><span class="error">Not selectable — ${blockedReason}</span>` : ""}
    `;

    card.append(input, label);
    list.append(card);
  }
}

function subvolumeCardMarkup(subvol: BtrfsSubvolume, isRequired: boolean): string {
  const size = subvolumeSizes.get(subvol.mountpoint);
  const sizeText = size === undefined ? "<span class='measuring'>measuring…</span>" : formatBytes(size);
  return `
    <strong>${subvol.subvol_path}</strong> mounted at <code>${subvol.mountpoint}</code>
    ${isRequired ? "<span class='muted'> (required)</span>" : ""}<br>
    <span class="muted size-text">${sizeText}</span>
  `;
}

/** Renders the picker instantly; sizes fill in as they arrive rather than blocking the step transition on them. */
function renderSubvolumeStep() {
  const list = document.querySelector<HTMLDivElement>("#subvolume-list")!;

  const candidates = candidateSubvolumes();
  if (selectedSubvolumePaths.size === 0) {
    for (const s of candidates) {
      if (DEFAULT_SELECTED.has(s.subvol_path)) selectedSubvolumePaths.add(s.subvol_path);
    }
  }

  list.innerHTML = "";
  for (const subvol of candidates) {
    const card = document.createElement("label");
    card.className = "card";
    card.dataset.mountpoint = subvol.mountpoint;

    const isRequired = subvol.subvol_path === "/@" && subvol.mountpoint === "/";
    const input = document.createElement("input");
    input.type = "checkbox";
    input.value = subvol.subvol_path;
    input.checked = selectedSubvolumePaths.has(subvol.subvol_path);
    input.disabled = isRequired; // root is mandatory
    if (input.disabled) input.checked = true;
    input.addEventListener("change", () => {
      if (input.checked) selectedSubvolumePaths.add(subvol.subvol_path);
      else selectedSubvolumePaths.delete(subvol.subvol_path);
      renderFitMeter();
    });

    const label = document.createElement("div");
    label.innerHTML = subvolumeCardMarkup(subvol, isRequired);

    card.append(input, label);
    list.append(card);
  }

  renderFitMeter();

  if (subvolumeSizes.size < candidates.length) {
    const stillMissing = candidates.filter((s) => !subvolumeSizes.has(s.mountpoint)).map((s) => s.mountpoint);
    sizesFetchPromise = invoke<Record<string, number>>("estimate_subvolume_sizes", { mountpoints: stillMissing })
      .then((sizes) => {
        for (const [mountpoint, bytes] of Object.entries(sizes)) subvolumeSizes.set(mountpoint, bytes);
        // Only re-render rows still on screen — the user may have moved on already.
        for (const subvol of candidates) {
          const card = list.querySelector<HTMLElement>(`[data-mountpoint="${CSS.escape(subvol.mountpoint)}"] div`);
          if (card) card.innerHTML = subvolumeCardMarkup(subvol, subvol.subvol_path === "/@" && subvol.mountpoint === "/");
        }
        renderFitMeter();
      })
      .catch((e) => setError(String(e)));
  } else {
    sizesFetchPromise = null;
  }
}

function renderFitMeter() {
  const meter = document.querySelector<HTMLDivElement>("#fit-meter")!;
  const disk = report?.disks.find((d) => d.path === selectedDestination);
  if (!disk) {
    meter.innerHTML = "";
    return;
  }

  const candidates = candidateSubvolumes();
  let totalBytes = 0;
  for (const subvol of candidates) {
    if (selectedSubvolumePaths.has(subvol.subvol_path)) {
      totalBytes += subvolumeSizes.get(subvol.mountpoint) ?? 0;
    }
  }
  const usableBytes = disk.size_bytes * 0.85;
  const fits = totalBytes <= usableBytes;
  const pct = Math.min(100, (totalBytes / usableBytes) * 100);

  meter.innerHTML = `
    <div class="meter-bar"><div class="meter-fill ${fits ? "ok" : "over"}" style="width:${pct}%"></div></div>
    <p class="${fits ? "muted" : "error"}">
      ${formatBytes(totalBytes)} selected / ${formatBytes(usableBytes)} usable on ${disk.path}
      (${formatBytes(disk.size_bytes)} raw, 85% ceiling)
    </p>
  `;
}

function renderLogEntry(index: number, total: number, phase: string, message: string, commands: string[], failed: boolean): string {
  return `
    <div class="log-entry${failed ? " log-failed" : ""}">
      <span class="log-index">${index}/${total}</span>
      <span class="log-phase">${escapeHtml(phase)}</span>
      <span class="log-message">${escapeHtml(message)}</span>
      ${commands.map((c) => `<pre class="log-command">${escapeHtml(c)}</pre>`).join("")}
    </div>`;
}

async function renderReviewStep() {
  const summary = document.querySelector<HTMLDivElement>("#validation-summary")!;
  const log = document.querySelector<HTMLDivElement>("#step-log")!;
  const executePanel = document.querySelector<HTMLDivElement>("#execute-panel")!;
  summary.innerHTML = "<p class='muted'>Building plan…</p>";
  log.innerHTML = "";
  executePanel.hidden = true;
  currentPlan = null;
  currentPlanSafe = false;

  try {
    const plan = await invoke<MigrationPlan>("build_migration_plan", {
      destination: selectedDestination,
      subvolumes: Array.from(selectedSubvolumePaths),
      sizes: Object.fromEntries(subvolumeSizes),
    });
    const validation = await invoke<ValidationReport>("validate_migration_plan", { plan });
    const steps = await invoke<StepPreview[]>("preview_migration_steps", { plan });

    currentPlan = plan;
    const safe = validation.fit.fits && validation.protected_disk_violation === null;
    currentPlanSafe = safe;
    summary.innerHTML = `
      <p class="${safe ? "ok-text" : "error"}">
        ${formatBytes(validation.fit.total_selected_bytes)} / ${formatBytes(validation.fit.usable_capacity_bytes)} usable
        — ${safe ? "safe to execute" : "NOT safe to execute"}
      </p>
      ${validation.protected_disk_violation ? `<p class="error">${validation.protected_disk_violation.reason}</p>` : ""}
    `;

    log.innerHTML = steps.map((step, i) => renderLogEntry(i + 1, steps.length, step.phase, step.description, step.commands, false)).join("");

    executePanel.hidden = !safe;
  } catch (e) {
    summary.innerHTML = `<p class="error">${escapeHtml(String(e))}</p>`;
  }
}

function escapeHtml(s: string): string {
  const div = document.createElement("div");
  div.textContent = s;
  return div.innerHTML;
}

function openConfirmPanel() {
  if (!currentPlan || !currentPlanSafe) return;
  const disk = report?.disks.find((d) => d.path === currentPlan!.destination_disk_path);
  document.querySelector<HTMLDivElement>("#confirm-disk-info")!.textContent = disk
    ? `${disk.path} — ${disk.model ?? "unknown model"} (${formatBytes(disk.size_bytes)})`
    : currentPlan.destination_disk_path;
  const input = document.querySelector<HTMLInputElement>("#confirm-input")!;
  input.value = "";
  document.querySelector<HTMLButtonElement>("#confirm-run-btn")!.disabled = true;
  document.querySelector<HTMLDivElement>("#confirm-panel")!.hidden = false;
  document.querySelector<HTMLDivElement>("#execute-panel")!.hidden = true;
}

function closeConfirmPanel() {
  document.querySelector<HTMLDivElement>("#confirm-panel")!.hidden = true;
  document.querySelector<HTMLDivElement>("#execute-panel")!.hidden = !currentPlanSafe;
}

async function runMigration() {
  if (!currentPlan) return;
  const confirmDevice = document.querySelector<HTMLInputElement>("#confirm-input")!.value;
  if (confirmDevice !== currentPlan.destination_disk_path) return;

  executing = true;
  closeConfirmPanel();
  document.querySelector<HTMLDivElement>("#execute-panel")!.hidden = true;
  document.querySelector<HTMLButtonElement>("#back-btn")!.disabled = true;
  document.querySelector<HTMLDivElement>("#execution-result")!.innerHTML = "<p class='muted'>Running migration — do not close this window…</p>";

  const log = document.querySelector<HTMLDivElement>("#step-log")!;
  log.innerHTML = "";
  let seen = 0;

  const unlistenLog = await listen<LogEvent>("migration-log", (event) => {
    seen++;
    const e = event.payload;
    const failed = e.level === "error" || e.message.startsWith("FAILED");
    log.insertAdjacentHTML("beforeend", renderLogEntry(e.step_index, e.step_total, e.phase, e.message, e.commands, failed));
    log.scrollTop = log.scrollHeight;
  });

  try {
    const outcome = await invoke<ExecutionOutcome>("execute_migration_plan", {
      plan: currentPlan,
      confirmDevice,
    });
    document.querySelector<HTMLDivElement>("#execution-result")!.innerHTML = `
      <div class="success-banner">
        Migration completed. Full log saved at <code>${escapeHtml(outcome.log_path)}</code>.
        Reboot and select the new disk in your firmware's boot menu to verify it before making any further changes.
      </div>`;
  } catch (e) {
    document.querySelector<HTMLDivElement>("#execution-result")!.innerHTML = `
      <div class="failure-banner">Migration failed: ${escapeHtml(String(e))}</div>`;
  } finally {
    unlistenLog();
    executing = false;
    document.querySelector<HTMLButtonElement>("#back-btn")!.disabled = false;
    if (seen === 0) {
      // Nothing streamed back at all — surface that rather than leaving a blank log.
      log.innerHTML = "<p class='muted'>No log output was received.</p>";
    }
  }
}

function showStep(step: StepName) {
  currentStep = step;
  setError("");
  for (const name of STEPS) {
    document.querySelector<HTMLElement>(`#step-${name}`)!.hidden = name !== step;
    document.querySelector<HTMLButtonElement>(`.step-tab[data-step="${name}"]`)!.classList.toggle("active", name === step);
  }
  document.querySelector<HTMLButtonElement>("#back-btn")!.disabled = step === STEPS[0] || executing || busy;
  document.querySelector<HTMLButtonElement>("#next-btn")!.hidden = step === "review";
  document.querySelector<HTMLButtonElement>("#next-btn")!.disabled = busy;
}

function setBusy(value: boolean) {
  busy = value;
  document.body.classList.toggle("busy", value);
  document.querySelector<HTMLButtonElement>("#next-btn")!.disabled = value;
  document.querySelector<HTMLButtonElement>("#back-btn")!.disabled = value || currentStep === STEPS[0] || executing;
}

async function goNext() {
  if (busy) return;
  const index = STEPS.indexOf(currentStep);
  if (currentStep === "destination") {
    if (!selectedDestination) {
      setError("Select a destination disk first.");
      return;
    }
    showStep("subvolumes");
    renderSubvolumeStep(); // renders instantly; size fetches continue in the background
    return;
  }
  if (currentStep === "subvolumes") {
    if (!selectedSubvolumePaths.size) {
      setError("Select at least the root subvolume.");
      return;
    }
    setBusy(true);
    try {
      // Only waits if a size fetch is still in flight — a no-op once it's settled.
      if (sizesFetchPromise) await sizesFetchPromise;
      showStep("review");
      await renderReviewStep();
    } finally {
      setBusy(false);
    }
    return;
  }
  if (index < STEPS.length - 1) showStep(STEPS[index + 1]);
}

function goBack() {
  if (busy) return;
  const index = STEPS.indexOf(currentStep);
  if (index > 0) showStep(STEPS[index - 1]);
}

window.addEventListener("DOMContentLoaded", async () => {
  document.querySelector("#next-btn")!.addEventListener("click", goNext);
  document.querySelector("#back-btn")!.addEventListener("click", goBack);
  document.querySelector("#execute-btn")!.addEventListener("click", openConfirmPanel);
  document.querySelector("#confirm-cancel-btn")!.addEventListener("click", closeConfirmPanel);
  document.querySelector("#confirm-run-btn")!.addEventListener("click", runMigration);
  document.querySelector<HTMLInputElement>("#confirm-input")!.addEventListener("input", (e) => {
    const value = (e.target as HTMLInputElement).value;
    document.querySelector<HTMLButtonElement>("#confirm-run-btn")!.disabled = value !== currentPlan?.destination_disk_path;
  });

  try {
    await loadDiscovery();
    renderDestinationStep();
  } catch (e) {
    setError(String(e));
  }
});
