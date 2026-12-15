<template>
  <UiDialog
    :open="runnerModalOpen"
    :title="modalTitle"
    max-width="4xl"
    @close="runnerModalOpen = false"
  >
    <div class="space-y-5">
      <!-- Top Environment, Load Profile & Run Name -->
      <div
        class="grid grid-cols-1 gap-4 rounded-lg border border-border bg-surface/50 p-4 md:grid-cols-3"
      >
        <div class="space-y-1.5">
          <label
            :for="titleInputId"
            class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
          >
            报告名称
          </label>
          <UiInput
            :id="titleInputId"
            v-model="runTitle"
            placeholder="留空按时间戳命名"
          />
        </div>

        <div class="space-y-1.5">
          <label
            :for="envSelectId"
            class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
          >
            运行环境
          </label>
          <UiSelect :id="envSelectId" v-model="selectedEnvId" aria-label="运行环境">
            <option value="">无环境（仅全局变量）</option>
            <option v-for="env in selectableEnvironments" :key="env.id" :value="env.id">
              {{ env.name }}
              {{ env.gateway_base_url ? `(${env.gateway_base_url})` : "" }}
            </option>
          </UiSelect>
        </div>

        <div class="space-y-1.5">
          <label
            :for="profileSelectId"
            class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
          >
            负载预设
          </label>
          <UiSelect
            :id="profileSelectId"
            :model-value="selectedProfileId"
            aria-label="负载预设"
            @update:model-value="applyProfilePreset"
          >
            <option value="">自定义参数</option>
            <option v-for="p in loadProfiles" :key="p.id" :value="p.id">
              {{ p.name }} ({{ p.model === "open_loop" ? `${p.qps} QPS` : "闭环" }} · {{ p.concurrency }} 并发)
            </option>
          </UiSelect>
        </div>
      </div>

      <!-- Single Request Summary OR Collection/Batch Weighted Request Selector -->
      <div
        v-if="runnerContext.mode === 'single' && runnerContext.draft"
        class="flex items-center justify-between gap-3 rounded-lg border bg-card px-4 py-3"
        :class="launchBlockReason ? 'border-rose-500/60' : 'border-border'"
      >
        <div class="flex min-w-0 items-center gap-2.5">
          <UiBadge variant="outline" class="uppercase font-mono">
            {{ runnerContext.draft.protocol }}
          </UiBadge>
          <span
            class="font-mono text-xs font-semibold shrink-0"
            :class="methodColorClass(runnerContext.draft.method)"
          >
            {{ runnerContext.draft.method }}
          </span>
          <span
            class="truncate font-mono text-sm"
            :class="
              runnerContext.draft.endpoint.trim()
                ? 'text-foreground'
                : 'text-rose-600 dark:text-rose-400'
            "
          >
            {{ runnerContext.draft.endpoint.trim() || "(未填写请求地址)" }}
          </span>
        </div>
        <span class="shrink-0 text-xs text-muted-foreground">
          {{ runnerContext.fromRunId ? "历史重跑" : runnerContext.draft.id ? "已保存请求" : "临时草稿" }}
        </span>
      </div>

      <div
        v-else-if="runnerContext.mode === 'collection' || runnerContext.mode === 'batch'"
        class="overflow-hidden rounded-lg border bg-card"
        :class="launchBlockReason ? 'border-rose-500/60' : 'border-border'"
      >
        <div
          class="flex items-center justify-between border-b border-border bg-muted/40 px-4 py-2.5"
        >
          <span class="text-xs font-semibold text-foreground">
            参与压测的接口与权重 ({{ enabledCount }}/{{ collectionRows.length }})
          </span>
          <div class="flex items-center gap-1.5">
            <UiButton variant="ghost" size="xs" @click="applyWeightPreset('equal')">
              均分
            </UiButton>
            <UiButton variant="ghost" size="xs" @click="applyWeightPreset('pareto')">
              二八
            </UiButton>
            <UiButton variant="ghost" size="xs" @click="applyWeightPreset('random')">
              随机
            </UiButton>
            <UiButton variant="ghost" size="xs" @click="toggleAll(true)">
              全选
            </UiButton>
            <UiButton variant="ghost" size="xs" @click="toggleAll(false)">
              清空
            </UiButton>
          </div>
        </div>

        <div
          v-if="collectionRows.length === 0"
          class="p-8 text-center text-sm text-muted-foreground"
        >
          暂无可压测接口
        </div>

        <div v-else class="max-h-56 divide-y divide-border overflow-y-auto">
          <div
            v-for="(item, idx) in collectionRows"
            :key="item.key"
            class="flex items-center justify-between px-4 py-2.5 transition-colors hover:bg-accent-soft-hover"
          >
            <div class="flex min-w-0 flex-1 items-center gap-3">
              <input
                type="checkbox"
                :checked="item.enabled"
                :aria-label="`参与压测 ${item.request.name}`"
                class="h-4 w-4 cursor-pointer rounded border-input accent-foreground"
                @change="item.enabled = !item.enabled"
              />
              <UiBadge variant="muted" class="uppercase font-mono text-[10px]">
                {{ item.request.protocol }}
              </UiBadge>
              <span
                class="w-14 shrink-0 font-mono text-xs font-semibold"
                :class="methodColorClass(item.request.method)"
              >
                {{ item.request.method }}
              </span>
              <div class="min-w-0 truncate">
                <span class="mr-2 text-sm font-medium text-foreground">
                  {{ item.request.name }}
                </span>
                <span class="font-mono text-xs text-muted-foreground">
                  {{ item.request.endpoint }}
                </span>
              </div>
            </div>
            <div class="ml-3 flex shrink-0 items-center gap-2">
              <UiButton
                v-if="runnerContext.mode === 'batch'"
                variant="ghost"
                size="xs"
                @click="openBatchItemInTab(idx)"
              >
                编辑
              </UiButton>
              <span class="text-xs text-muted-foreground whitespace-nowrap">权重</span>
              <UiInput
                :model-value="item.weight"
                type="number"
                min="1"
                size="sm"
                mono
                :aria-label="`${item.request.name} 权重`"
                :disabled="!item.enabled"
                class="w-20 text-right text-xs tabular-nums"
                @update:model-value="
                  (v) => (item.weight = Math.max(1, Number(v) || 1))
                "
              />
            </div>
          </div>
        </div>
      </div>

      <p
        v-if="launchBlockReason"
        :role="isWindowFocused ? 'alert' : undefined"
        class="rounded-lg border border-rose-300 bg-rose-50 px-3.5 py-2 text-xs text-rose-700 dark:border-rose-900 dark:bg-rose-950/40 dark:text-rose-300"
      >
        {{ launchBlockReason }}
      </p>

      <!-- Load Shaping Config -->
      <LoadConfigForm
        v-model="loadConfig"
        :assert-spec="assertSpec"
        @update:assert-spec="(v) => (assertSpec = v)"
      />
    </div>

    <template #footer>
      <div class="flex w-full items-center justify-between gap-3">
        <span class="hidden sm:inline text-xs text-muted-foreground">
          运行期间可实时动态调整目标 QPS 与并发上限
        </span>
        <div class="flex items-center gap-2 ml-auto">
          <UiButton variant="outline" @click="runnerModalOpen = false">
            取消
          </UiButton>
          <UiButton
            variant="default"
            :loading="launching"
            :disabled="Boolean(launchBlockReason)"
            @click="launchRun"
          >
            <Play v-if="!launching" class="h-3.5 w-3.5" />
            <span>启动压测</span>
          </UiButton>
        </div>
      </div>
    </template>
  </UiDialog>
</template>

<script setup lang="ts">
import { computed, ref, useId, watch } from "vue";
import { isWindowFocused } from "../../modules/activity";
import { useRouter } from "vue-router";
import { Play } from "lucide-vue-next";
import { api } from "../../api/workspace";
import type {
  AssertSpec,
  CreateRunRequest,
  LoadConfig,
  RequestDraft,
} from "../../api/types";
import {
  cloneJson,
  createDefaultLoadConfig,
  methodColorClass,
  normalizeDraftForApi,
} from "../../helpers/format";
import { toast } from "../../modules/toast";
import {
  activeEnvironmentId,
  collections,
  findCollectionById,
  flattenCollectionRequests,
  formatLocalTimestamp,
  loadProfiles,
  openDraftInNewTab,
  refreshMeta,
  runnerContext,
  runnerModalOpen,
  selectableEnvironments,
} from "../../stores/workspace";
import LoadConfigForm from "../common/LoadConfigForm.vue";
import UiBadge from "../ui/UiBadge.vue";
import UiButton from "../ui/UiButton.vue";
import UiDialog from "../ui/UiDialog.vue";
import UiInput from "../ui/UiInput.vue";
import UiSelect from "../ui/UiSelect.vue";

interface SelectableRequestRow {
  key: string;
  folderPath: string;
  request: RequestDraft;
  enabled: boolean;
  weight: number;
}

const router = useRouter();
const titleInputId = useId();
const envSelectId = useId();
const profileSelectId = useId();
const runTitle = ref("");
const selectedEnvId = ref("");
const selectedProfileId = ref("");
const loadConfig = ref<LoadConfig>(createDefaultLoadConfig());
const assertSpec = ref<AssertSpec | null>(null);
const collectionRows = ref<SelectableRequestRow[]>([]);
const launching = ref(false);

const modalTitle = computed(() => {
  if (runnerContext.value.mode === "collection") {
    return `集合压测：${runnerContext.value.collectionName ?? ""}`;
  }
  if (runnerContext.value.mode === "batch") {
    return `重跑批量压测：${runnerContext.value.initialTitle ?? ""}`;
  }
  return `发起压测：${runnerContext.value.draft?.name || "当前请求"}`;
});

const enabledCount = computed(
  () => collectionRows.value.filter((r) => r.enabled).length,
);

const launchBlockReason = computed<string | null>(() => {
  if (
    runnerContext.value.mode === "collection" ||
    runnerContext.value.mode === "batch"
  ) {
    if (collectionRows.value.length === 0) {
      return "暂无可压测接口";
    }
    if (enabledCount.value === 0) {
      return "至少勾选一个接口";
    }
    return null;
  }
  if (!runnerContext.value.draft?.endpoint.trim()) {
    return "缺少请求地址或网关路径";
  }
  return null;
});

watch(runnerModalOpen, (open) => {
  if (!open) return;
  const ctx = runnerContext.value;
  selectedEnvId.value =
    ctx.initialEnvId &&
    selectableEnvironments.value.some((e) => e.id === ctx.initialEnvId)
      ? ctx.initialEnvId
      : (activeEnvironmentId.value ?? "");
  selectedProfileId.value = "";
  loadConfig.value = ctx.initialLoadConfig
    ? cloneJson(ctx.initialLoadConfig)
    : createDefaultLoadConfig();
  assertSpec.value = ctx.initialAssertSpec
    ? cloneJson(ctx.initialAssertSpec)
    : null;

  if (ctx.mode === "single") {
    const isSaved = Boolean(ctx.draft?.id);
    const name = ctx.draft?.name?.trim() || "";
    runTitle.value = isSaved && name ? name : "";
  } else if (ctx.mode === "batch") {
    runTitle.value = "";
  } else {
    runTitle.value = ctx.collectionName ?? "";
  }

  if (ctx.mode === "collection" && ctx.collectionId) {
    const node = findCollectionById(collections.value, ctx.collectionId);
    collectionRows.value = node
      ? flattenCollectionRequests(node).map((r) => ({
          key: r.request.id,
          folderPath: r.folderPath,
          request: r.request,
          enabled: true,
          weight: Math.max(1, r.request.weight || 1),
        }))
      : [];
  } else if (ctx.mode === "batch" && ctx.batchDrafts) {
    collectionRows.value = ctx.batchDrafts.map((d, idx) => ({
      key: `batch-${idx}`,
      folderPath: "",
      request: d,
      enabled: true,
      weight: Math.max(1, d.weight || 1),
    }));
  } else {
    collectionRows.value = [];
  }
});

function openBatchItemInTab(idx: number): void {
  const row = collectionRows.value[idx];
  if (!row) return;
  const copy = cloneJson(row.request);
  copy.id = null;
  copy.collection_id = null;
  openDraftInNewTab(copy);
  runnerModalOpen.value = false;
}

function toggleAll(on: boolean): void {
  for (const row of collectionRows.value) {
    row.enabled = on;
  }
}

function applyWeightPreset(preset: "equal" | "pareto" | "random"): void {
  const enabled = collectionRows.value.filter((r) => r.enabled);
  if (enabled.length === 0) return;
  if (preset === "equal") {
    for (const row of enabled) row.weight = 1;
    return;
  }
  if (preset === "pareto") {
    const hotCount = Math.max(1, Math.ceil(enabled.length * 0.2));
    enabled.forEach((row, idx) => {
      row.weight = idx < hotCount ? 8 : 1;
    });
    return;
  }
  for (const row of enabled) {
    row.weight = Math.floor(Math.random() * 10) + 1;
  }
}

function applyProfilePreset(profileId: string): void {
  selectedProfileId.value = profileId;
  if (!profileId) return;
  const found = loadProfiles.value.find((p) => p.id === profileId);
  if (!found) return;
  loadConfig.value = {
    model: found.model,
    qps: found.qps ?? null,
    concurrency: found.concurrency,
    requests: found.requests ?? null,
    duration_secs: found.duration_secs ?? null,
    warmup_secs: found.warmup_secs,
    ramp_secs: found.ramp_secs,
    ramp_from_qps: found.ramp_from_qps ?? null,
    ramp_from_concurrency: found.ramp_from_concurrency ?? null,
    ramp_stages: found.ramp_stages ? cloneJson(found.ramp_stages) : [],
    timeout_secs: found.timeout_secs,
    connect_timeout_secs: found.connect_timeout_secs,
    token_refresh_skew_secs: found.token_refresh_skew_secs,
    include_request_id: found.include_request_id,
    trace_sampled: found.trace_sampled,
    processes: found.processes,
    qps_mode: found.qps_mode,
    requests_mode: found.requests_mode,
    loop_enabled: found.loop_enabled,
    rounds: found.rounds ?? null,
    loop_interval_secs: found.loop_interval_secs,
    expected_reasons: cloneJson(found.expected_reasons ?? []),
    detail_retain_days: found.detail_retain_days ?? null,
    detail_retain_rows: found.detail_retain_rows ?? null,
    detail_sample_rate: found.detail_sample_rate ?? null,
    request_selection: found.request_selection ?? null,
    tenant_selection: found.tenant_selection ?? null,
    traffic_shape: found.traffic_shape ? cloneJson(found.traffic_shape) : null,
    guard: found.guard ? cloneJson(found.guard) : null,
    callbacks: found.callbacks ? cloneJson(found.callbacks) : null,
  };
  assertSpec.value = found.assert ? cloneJson(found.assert) : null;
}

async function launchRun(): Promise<void> {
  const cfg = loadConfig.value;
  const explicitTitle = runTitle.value.trim();
  const ts = formatLocalTimestamp();
  const body: CreateRunRequest = {
    title: explicitTitle || null,
    environment_id: selectedEnvId.value || null,
    load_profile_id: selectedProfileId.value || null,
    mode: cfg.loop_enabled ? "loop" : "once",
    model: cfg.model,
    qps: cfg.model === "open_loop" ? (cfg.qps ?? 20) : null,
    concurrency: cfg.concurrency,
    requests: cfg.requests ?? null,
    duration_secs: cfg.duration_secs ?? null,
    warmup_secs: cfg.warmup_secs,
    ramp_secs: cfg.ramp_secs,
    ramp_from_qps: cfg.ramp_from_qps ?? null,
    ramp_from_concurrency: cfg.ramp_from_concurrency ?? null,
    ramp_stages:
      cfg.ramp_stages && cfg.ramp_stages.length > 0 ? cfg.ramp_stages : null,
    timeout_secs: cfg.timeout_secs,
    connect_timeout_secs: cfg.connect_timeout_secs,
    token_refresh_skew_secs: cfg.token_refresh_skew_secs,
    include_request_id: cfg.include_request_id,
    trace_sampled: cfg.trace_sampled,
    processes: cfg.processes,
    qps_mode: cfg.qps_mode,
    requests_mode: cfg.requests_mode,
    loop_enabled: cfg.loop_enabled,
    rounds: cfg.loop_enabled ? (cfg.rounds ?? null) : null,
    clear_rounds: cfg.loop_enabled && !cfg.rounds ? true : null,
    loop_interval_secs: cfg.loop_interval_secs,
    expected_reasons: cfg.expected_reasons,
    detail_retain_days: cfg.detail_retain_days ?? null,
    detail_retain_rows: cfg.detail_retain_rows ?? null,
    detail_sample_rate: cfg.detail_sample_rate ?? null,
    request_selection: cfg.request_selection ?? null,
    tenant_selection: cfg.tenant_selection ?? null,
    traffic_shape: cfg.traffic_shape ?? null,
    guard: cfg.guard ?? null,
    callbacks:
      cfg.callbacks && cfg.callbacks.endpoint_ids.length > 0
        ? cfg.callbacks
        : null,
    assert: assertSpec.value,
  };

  if (runnerContext.value.mode === "collection") {
    const selected = collectionRows.value
      .filter((r) => r.enabled && r.request.id)
      .map((r) => ({
        request_id: r.request.id as string,
        weight: Math.max(1, Number(r.weight) || 1),
      }));
    if (selected.length === 0) {
      toast.error("至少勾选一个接口");
      return;
    }
    body.collection_id = runnerContext.value.collectionId ?? null;
    body.selected_requests = selected;
  } else if (runnerContext.value.mode === "batch") {
    const drafts = collectionRows.value
      .filter((r) => r.enabled)
      .map((r) =>
        normalizeDraftForApi({
          ...r.request,
          id: null,
          collection_id: null,
          weight: Math.max(1, Number(r.weight) || 1),
        }),
      );
    if (drafts.length === 0) {
      toast.error("至少勾选一个接口");
      return;
    }
    body.adhoc_requests = drafts;
    if (!body.title) {
      const baseName = runnerContext.value.initialTitle?.trim() || "批量压测";
      body.title = `${baseName} · ${ts}`;
    }
  } else if (runnerContext.value.draft) {
    if (!runnerContext.value.draft.endpoint.trim()) {
      toast.error("缺少请求地址或路径");
      return;
    }
    const normalized = normalizeDraftForApi(runnerContext.value.draft);
    body.adhoc_request = normalized;
    if (!body.title && !normalized.id) {
      const label =
        normalized.name &&
        normalized.name !== "新建请求" &&
        normalized.name !== "未命名请求"
          ? normalized.name
          : `${normalized.method} ${normalized.endpoint.slice(0, 36)}`;
      body.title = `${label} · ${ts}`;
    }
  }

  launching.value = true;
  try {
    const created = await api.createRun(body);
    runnerModalOpen.value = false;
    void refreshMeta();
    toast.success(`已启动 (${created.id.slice(0, 8)})`);
    await router.push({ name: "run-detail", params: { id: created.id } });
  } finally {
    launching.value = false;
  }
}
</script>
