<template>
  <div class="min-h-0 w-full flex-1 overflow-y-auto bg-surface">
    <div class="mx-auto max-w-[1440px] space-y-3.5 px-3 py-4 sm:px-5">
      <!-- Load / Refresh Error Alerts -->
      <div
        v-if="loadError && run"
        :role="isWindowFocused ? 'alert' : 'status'"
        class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-rose-300 bg-rose-50 px-3.5 py-2 text-xs text-rose-700 dark:border-rose-900 dark:bg-rose-950/40 dark:text-rose-300"
      >
        <span>报告数据加载失败：{{ loadError }}</span>
        <UiButton variant="outline" size="xs" @click="loadRun">重试</UiButton>
      </div>
      <div
        v-else-if="refreshError && run"
        role="status"
        class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-300 bg-amber-50 px-3.5 py-2 text-xs text-amber-800 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-300"
      >
        <span class="min-w-0 break-words">
          刷新失败{{ isRunning ? "（自动重试中）" : "" }}：{{ refreshError }}
        </span>
        <UiButton variant="outline" size="xs" @click="retryRefresh">重试</UiButton>
      </div>

      <!-- Compact Top Header & Actions (Mazbri airy open topbar, zero bottom line) -->
      <div class="flex flex-wrap items-center justify-between gap-3 pb-0.5">
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <UiButton
              variant="outline"
              size="icon-sm"
              aria-label="返回压测报告"
              @click="router.push({ name: 'runs' })"
            >
              <ArrowLeft class="h-4 w-4" />
            </UiButton>
            <h1 class="min-w-0 break-words text-base font-semibold tracking-tight text-foreground sm:text-lg">
              {{ run?.title || "压测报告" }}
            </h1>
            <UiBadge v-if="run" :variant="runStatusBadgeVariant(run.status)">
              {{ formatRunStatus(run.status) }}
            </UiBadge>
            <UiBadge
              v-if="run?.verdict && run.verdict.result !== 'none'"
              :variant="verdictVariant(run.verdict.result)"
            >
              SLA {{ formatVerdictResult(run.verdict.result) }}
            </UiBadge>
          </div>
          <div class="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[11px] text-muted-foreground tabular-nums sm:pl-9">
            <span v-if="run?.environment_name">环境 <strong class="text-foreground">{{ run.environment_name }}</strong></span>
            <span v-if="gatewayBaseUrl">网关 <strong class="text-foreground">{{ gatewayBaseUrl }}</strong></span>
            <span v-if="run?.started_at">时间 {{ formatTimeMs(run.started_at) }}</span>
            <span v-if="summary?.effective_elapsed_ms != null">时长 {{ formatDurationMs(summary.effective_elapsed_ms) }}</span>
            <span v-if="run">
              {{ run.current_qps ? `${run.current_qps} QPS` : "不限速" }} · {{ run.current_concurrency ?? "-" }} 并发 · {{ run.processes ?? 1 }} 进程
            </span>
            <span class="opacity-70">ID {{ id.slice(0, 8) }}</span>
          </div>
        </div>

        <div v-if="run" class="flex flex-wrap items-center gap-1.5">
          <UiButton
            v-if="isRunning"
            variant="destructive"
            size="sm"
            :disabled="actionBusy !== null || run.status === 'stopping'"
            @click="handleStop"
          >
            <Square class="h-3.5 w-3.5" />
            <span>{{ actionBusy === "stop" || run.status === "stopping" ? "停止中…" : "停止" }}</span>
          </UiButton>
          <UiButton
            v-if="canResume"
            variant="default"
            size="sm"
            :disabled="actionBusy !== null"
            @click="handleResume"
          >
            <Play class="h-3.5 w-3.5" />
            <span>{{ actionBusy === "resume" ? "恢复中…" : "续跑" }}</span>
          </UiButton>
          <UiButton variant="default" size="sm" :loading="replaying" @click="handleRerun">
            <RotateCcw v-if="!replaying" class="h-3.5 w-3.5" />
            <span>重跑</span>
          </UiButton>
          <UiButton
            variant="outline"
            size="sm"
            @click="router.push({ name: 'run-compare', query: { base: id } })"
          >
            <GitCompare class="h-3.5 w-3.5" />
            <span>对比</span>
          </UiButton>
          <UiButton
            variant="outline"
            size="sm"
            :disabled="exportingKind !== null"
            @click="downloadReport('json')"
          >
            <Download class="h-3.5 w-3.5" />
            <span>{{ exportingKind === "json" ? "导出中…" : "JSON" }}</span>
          </UiButton>
          <UiButton
            variant="outline"
            size="sm"
            :disabled="exportingKind !== null"
            @click="downloadReport('html')"
          >
            <FileCode2 class="h-3.5 w-3.5" />
            <span>{{ exportingKind === "html" ? "导出中…" : "HTML" }}</span>
          </UiButton>
        </div>
      </div>

      <UiCard
        v-if="loadError && !run"
        :role="isWindowFocused ? 'alert' : 'status'"
        class="space-y-3 p-6 text-center"
      >
        <h2 class="text-sm font-semibold text-foreground">加载失败</h2>
        <p class="mx-auto max-w-md break-words text-xs text-muted-foreground">{{ loadError }}</p>
        <div class="flex justify-center gap-2">
          <UiButton variant="outline" size="sm" @click="router.push({ name: 'runs' })">返回</UiButton>
          <UiButton variant="default" size="sm" @click="loadRun">重试</UiButton>
        </div>
      </UiCard>

      <UiCard v-else-if="!run" class="p-8 text-center text-sm text-muted-foreground">
        加载中…
      </UiCard>

      <template v-else>
        <!-- Error & Integrity Banners -->
        <div
          v-if="run.error"
          class="rounded-lg border border-rose-500/30 bg-rose-500/10 px-3.5 py-2 font-mono text-xs text-rose-700 dark:text-rose-400"
        >
          任务错误：{{ run.error }}
        </div>
        <div
          v-if="integrityWarnings.length"
          class="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3.5 py-2 font-mono text-xs text-amber-800 dark:text-amber-300"
        >
          数据完整性提示：{{ integrityWarnings.join("；") }}
        </div>

        <!-- Live Traffic Tuner (running only) -->
        <UiCard v-if="isRunning" class="px-3.5 py-2.5">
          <form class="flex flex-wrap items-end gap-3" @submit.prevent="applyTrafficPatch">
            <div class="space-y-1">
              <label class="block text-[11px] font-medium text-muted-foreground">模式</label>
              <UiSelect
                :model-value="tuneMode"
                size="sm"
                wrapper-class="w-28"
                :disabled="actionBusy === 'tune'"
                @update:model-value="(v) => (tuneMode = v as 'fixed' | 'random_walk' | 'random_step')"
              >
                <option value="fixed">固定</option>
                <option value="random_walk">随机游走</option>
                <option value="random_step">随机跳变</option>
              </UiSelect>
            </div>
            <template v-if="tuneMode === 'fixed'">
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">目标 QPS</label>
                <UiInput
                  :model-value="tuneQps"
                  type="number"
                  min="1"
                  size="sm"
                  mono
                  :disabled="actionBusy === 'tune'"
                  class="w-28"
                  @update:model-value="(v) => (tuneQps = Math.max(1, Number(v) || 1))"
                />
              </div>
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">并发上限</label>
                <UiInput
                  :model-value="tuneConcurrency"
                  type="number"
                  min="1"
                  size="sm"
                  mono
                  :disabled="actionBusy === 'tune'"
                  class="w-28"
                  @update:model-value="(v) => (tuneConcurrency = Math.max(1, Number(v) || 1))"
                />
              </div>
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">过渡 (秒)</label>
                <UiInput
                  :model-value="tuneRampSecs"
                  type="number"
                  min="0"
                  size="sm"
                  mono
                  :disabled="actionBusy === 'tune'"
                  class="w-20"
                  @update:model-value="(v) => (tuneRampSecs = Math.max(0, Number(v) || 0))"
                />
              </div>
            </template>
            <template v-else>
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">QPS 区间</label>
                <div class="flex items-center gap-1">
                  <UiInput
                    :model-value="tuneQpsMin"
                    type="number"
                    min="1"
                    size="sm"
                    mono
                    :disabled="actionBusy === 'tune'"
                    class="w-20"
                    @update:model-value="(v) => (tuneQpsMin = Math.max(1, Number(v) || 1))"
                  />
                  <span class="text-xs text-muted-foreground">–</span>
                  <UiInput
                    :model-value="tuneQpsMax"
                    type="number"
                    min="1"
                    size="sm"
                    mono
                    :disabled="actionBusy === 'tune'"
                    class="w-20"
                    @update:model-value="(v) => (tuneQpsMax = Math.max(1, Number(v) || 1))"
                  />
                </div>
              </div>
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">并发区间</label>
                <div class="flex items-center gap-1">
                  <UiInput
                    :model-value="tuneConcMin"
                    type="number"
                    min="1"
                    size="sm"
                    mono
                    :disabled="actionBusy === 'tune'"
                    class="w-20"
                    @update:model-value="(v) => (tuneConcMin = Math.max(1, Number(v) || 1))"
                  />
                  <span class="text-xs text-muted-foreground">–</span>
                  <UiInput
                    :model-value="tuneConcMax"
                    type="number"
                    min="1"
                    size="sm"
                    mono
                    :disabled="actionBusy === 'tune'"
                    class="w-20"
                    @update:model-value="(v) => (tuneConcMax = Math.max(1, Number(v) || 1))"
                  />
                </div>
              </div>
              <div class="space-y-1">
                <label class="block text-[11px] font-medium text-muted-foreground">周期 (秒)</label>
                <UiInput
                  :model-value="tuneIntervalSecs"
                  type="number"
                  min="1"
                  max="3600"
                  size="sm"
                  mono
                  :disabled="actionBusy === 'tune'"
                  class="w-20"
                  @update:model-value="(v) => (tuneIntervalSecs = Math.max(1, Number(v) || 15))"
                />
              </div>
            </template>
            <UiButton type="submit" variant="default" size="sm" :disabled="actionBusy !== null">
              {{ actionBusy === "tune" ? "下发中…" : "应用" }}
            </UiButton>
            <UiButton
              type="button"
              variant="outline"
              size="sm"
              :disabled="actionBusy !== null"
              @click="togglePause"
            >
              {{ stats?.paused ? "恢复" : "暂停" }}
            </UiButton>
          </form>
        </UiCard>

        <!-- 5-Card Executive KPI Strip (tight, zero redundancy) -->
        <div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-5">
          <UiCard
            v-for="card in kpiCards"
            :key="card.label"
            class="min-w-0 space-y-0.5 p-3"
          >
            <div class="truncate text-[11px] font-medium text-muted-foreground">
              {{ card.label }}
            </div>
            <div
              class="truncate font-mono text-base font-semibold tracking-tight tabular-nums sm:text-lg"
              :class="card.colorClass ?? 'text-foreground'"
              :title="String(card.value)"
            >
              {{ card.value }}
            </div>
            <div
              v-if="card.sub"
              class="truncate font-mono text-[11px] text-muted-foreground tabular-nums"
              :title="card.sub"
            >
              {{ card.sub }}
            </div>
          </UiCard>
        </div>

        <!-- HERO: JMeter-Style Product Aggregate Table (Mazbri borderless header + rounded thead, zero horizontal scroll) -->
        <UiCard class="overflow-hidden">
          <div class="flex flex-wrap items-center justify-between gap-2 px-4 pt-3.5 pb-2">
            <div class="flex items-center gap-2">
              <h2 class="text-[13px] font-semibold text-foreground">压测产品汇总</h2>
              <span class="font-mono text-[11px] text-muted-foreground tabular-nums">
                {{ productRows.length }} 个产品
              </span>
            </div>
            <div v-if="statusEntries.length" class="flex flex-wrap items-center gap-1.5 font-mono text-[11px] tabular-nums">
              <span
                v-for="[code, cnt] in statusEntries"
                :key="code"
                class="rounded-full px-2 py-0.5"
                :class="
                  code.startsWith('2')
                    ? 'bg-[var(--status-ok-bg)] text-[var(--status-ok-fg)]'
                    : 'bg-[var(--status-err-bg)] text-[var(--status-err-fg)]'
                "
              >
                HTTP {{ code === "none" ? "无响应" : code }} × {{ cnt }}
              </span>
            </div>
          </div>

          <div v-if="productRows.length === 0" class="px-4 pb-6 pt-2 text-center text-xs text-muted-foreground">
            暂无产品统计数据
          </div>

          <div v-else class="overflow-x-auto px-4 pb-3.5">
            <table class="w-full border-collapse text-right font-mono text-xs tabular-nums">
              <thead>
                <tr class="bg-[var(--table-thead-bg)] text-[11px] text-muted-foreground">
                  <th class="rounded-l-lg px-3 py-2 text-left font-sans font-medium">产品</th>
                  <th class="px-2.5 py-2 font-medium">请求数</th>
                  <th class="px-2.5 py-2 font-medium">失败 / 率</th>
                  <th class="px-2.5 py-2 font-medium">QPS</th>
                  <th class="px-2.5 py-2 font-medium">耗时 (均 / 极值)</th>
                  <th class="px-2.5 py-2 font-medium">分位 (P50~P99)</th>
                  <th class="px-2.5 py-2 font-medium">报文 (均 / 大)</th>
                  <th class="rounded-r-lg px-3 py-2 font-medium">带宽 (发 / 收)</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-border/40">
                <tr
                  v-for="g in productRows"
                  :key="g.product_id"
                  class="transition-colors hover:bg-[var(--row-hover)]"
                >
                  <td
                    class="px-3 py-2 text-left align-middle"
                    :title="g.endpoint_path ? `${g.method ? g.method + ' ' : ''}${g.endpoint_path}` : undefined"
                  >
                    <div class="font-sans font-semibold text-foreground">
                      {{ g.endpoint_name || g.product_id }}
                    </div>
                    <div
                      v-if="g.product_id && g.product_id !== (g.endpoint_name || g.product_id)"
                      class="mt-0.5 text-[11px] text-muted-foreground"
                    >
                      {{ g.product_id }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold text-foreground">{{ g.samples.toLocaleString() }}</div>
                    <div class="mt-0.5 text-[11px] text-muted-foreground">
                      {{ g.share_pct != null ? `${g.share_pct.toFixed(1)}%` : "-" }}
                    </div>
                  </td>
                  <td
                    class="whitespace-nowrap px-2.5 py-2 align-middle"
                    :class="g.failure > 0 ? 'text-rose-600 dark:text-rose-400' : 'text-emerald-600 dark:text-emerald-400'"
                  >
                    <div class="font-semibold">{{ g.failure.toLocaleString() }}</div>
                    <div class="mt-0.5 text-[11px] opacity-85">
                      {{ g.error_rate != null ? `${(g.error_rate * 100).toFixed(2)}%` : "0.00%" }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold text-foreground">{{ g.qps != null ? g.qps.toFixed(1) : "-" }}</div>
                    <div class="mt-0.5 text-[11px] text-muted-foreground">req/s</div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold text-foreground">{{ formatLatencyUs(g.avg_us) }}</div>
                    <div class="mt-0.5 text-[11px] text-muted-foreground">
                      {{ formatLatencyUs(g.min_us) }} ~ {{ formatLatencyUs(g.max_us) }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div>
                      <span class="text-[11px] text-muted-foreground">P95</span>
                      <span class="ml-1 font-semibold text-foreground">{{ formatLatencyUs(g.p95_us) }}</span>
                      <span class="mx-1 text-border">·</span>
                      <span class="text-[11px] text-muted-foreground">P99</span>
                      <span class="ml-1 font-semibold text-foreground">{{ formatLatencyUs(g.p99_us) }}</span>
                    </div>
                    <div class="mt-0.5 text-[11px] text-muted-foreground">
                      P50 {{ formatLatencyUs(g.p50_us) }} · P90 {{ formatLatencyUs(g.p90_us) }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div>
                      <span class="text-[11px] text-muted-foreground">发</span>
                      <span class="ml-1 text-foreground">{{ formatBytes(g.avg_request_bytes) }}</span>
                      <span class="ml-0.5 text-[11px] text-muted-foreground">({{ formatBytes(g.max_request_bytes) }})</span>
                    </div>
                    <div class="mt-0.5">
                      <span class="text-[11px] text-muted-foreground">收</span>
                      <span class="ml-1 text-foreground">{{ formatBytes(g.avg_bytes) }}</span>
                      <span class="ml-0.5 text-[11px] text-muted-foreground">({{ formatBytes(g.max_bytes) }})</span>
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-3 py-2 align-middle">
                    <div class="text-muted-foreground">↑ {{ formatRate(g.sent_bps) }}</div>
                    <div class="mt-0.5 text-foreground">↓ {{ formatRate(g.recv_bps) }}</div>
                  </td>
                </tr>
              </tbody>
              <tfoot v-if="totalRow">
                <tr class="bg-muted/55 text-foreground">
                  <td class="rounded-l-lg px-3 py-2 text-left align-middle">
                    <div class="font-sans font-semibold">合计 (TOTAL)</div>
                    <div class="mt-0.5 text-[11px] font-normal text-muted-foreground">
                      {{ productRows.length }} 个产品
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold">{{ totalRow.samples.toLocaleString() }}</div>
                    <div class="mt-0.5 text-[11px] font-normal text-muted-foreground">100%</div>
                  </td>
                  <td
                    class="whitespace-nowrap px-2.5 py-2 align-middle"
                    :class="totalRow.failure > 0 ? 'text-rose-600 dark:text-rose-400' : 'text-emerald-600 dark:text-emerald-400'"
                  >
                    <div class="font-semibold">{{ totalRow.failure.toLocaleString() }}</div>
                    <div class="mt-0.5 text-[11px] font-normal">
                      {{ totalRow.error_rate != null ? `${(totalRow.error_rate * 100).toFixed(2)}%` : "0.00%" }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold">{{ totalRow.qps != null ? totalRow.qps.toFixed(1) : "-" }}</div>
                    <div class="mt-0.5 text-[11px] font-normal text-muted-foreground">req/s</div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold">{{ formatLatencyUs(totalRow.avg_us) }}</div>
                    <div class="mt-0.5 text-[11px] font-normal text-muted-foreground">
                      {{ formatLatencyUs(totalRow.min_us) }} ~ {{ formatLatencyUs(totalRow.max_us) }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div class="font-semibold">
                      <span class="text-[11px] font-normal text-muted-foreground">P95</span>
                      <span class="ml-1">{{ formatLatencyUs(totalRow.p95_us) }}</span>
                      <span class="mx-1 font-normal text-border">·</span>
                      <span class="text-[11px] font-normal text-muted-foreground">P99</span>
                      <span class="ml-1">{{ formatLatencyUs(totalRow.p99_us) }}</span>
                    </div>
                    <div class="mt-0.5 text-[11px] font-normal text-muted-foreground">
                      P50 {{ formatLatencyUs(totalRow.p50_us) }} · P90 {{ formatLatencyUs(totalRow.p90_us) }}
                    </div>
                  </td>
                  <td class="whitespace-nowrap px-2.5 py-2 align-middle">
                    <div>
                      <span class="text-[11px] font-normal text-muted-foreground">发</span>
                      <span class="ml-1 font-semibold">{{ formatBytes(totalRow.avg_request_bytes) }}</span>
                      <span class="ml-0.5 text-[11px] font-normal text-muted-foreground">({{ formatBytes(totalRow.max_request_bytes) }})</span>
                    </div>
                    <div class="mt-0.5">
                      <span class="text-[11px] font-normal text-muted-foreground">收</span>
                      <span class="ml-1 font-semibold">{{ formatBytes(totalRow.avg_bytes) }}</span>
                      <span class="ml-0.5 text-[11px] font-normal text-muted-foreground">({{ formatBytes(totalRow.max_bytes) }})</span>
                    </div>
                  </td>
                  <td class="whitespace-nowrap rounded-r-lg px-3 py-2 align-middle">
                    <div class="font-normal text-muted-foreground">↑ {{ formatRate(totalRow.sent_bps) }}</div>
                    <div class="mt-0.5 font-semibold">↓ {{ formatRate(totalRow.recv_bps) }}</div>
                  </td>
                </tr>
              </tfoot>
            </table>
          </div>
        </UiCard>

        <!-- SLA Verdict & Top Errors (Mazbri borderless matte tiles, zero table lines) -->
        <div
          v-if="slaRows.length > 0 || topErrors.length > 0"
          class="grid grid-cols-1 gap-3"
          :class="slaRows.length > 0 && topErrors.length > 0 ? 'lg:grid-cols-2' : ''"
        >
          <UiCard v-if="slaRows.length > 0" class="px-4 py-3.5">
            <div class="mb-2.5 flex items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <h2 class="text-[13px] font-semibold text-foreground">SLA 达标对照</h2>
                <span class="font-mono text-[11px] text-muted-foreground tabular-nums">
                  {{ slaRows.filter((r) => r.passed).length }}/{{ slaRows.length }} 项达标
                </span>
              </div>
              <UiBadge v-if="run.verdict" :variant="verdictVariant(run.verdict.result)">
                {{ formatVerdictResult(run.verdict.result) }}
              </UiBadge>
            </div>
            <div
              class="grid gap-2.5"
              :class="
                topErrors.length > 0
                  ? 'grid-cols-1 sm:grid-cols-2'
                  : slaRows.length <= 2
                    ? 'grid-cols-1 sm:grid-cols-2'
                    : slaRows.length === 3
                      ? 'grid-cols-1 sm:grid-cols-3'
                      : 'grid-cols-2 lg:grid-cols-4'
              "
            >
              <div
                v-for="row in slaRows"
                :key="row.key"
                class="flex items-center justify-between gap-3 rounded-lg px-3.5 py-2.5"
                :class="row.passed ? 'bg-muted/55' : 'bg-[var(--status-err-bg)]'"
              >
                <div class="min-w-0">
                  <div class="flex items-center gap-1.5 text-xs font-medium text-foreground">
                    <CheckCircle2
                      v-if="row.passed"
                      class="h-3.5 w-3.5 shrink-0 text-[var(--status-ok-fg)]"
                    />
                    <XCircle
                      v-else
                      class="h-3.5 w-3.5 shrink-0 text-[var(--status-err-fg)]"
                    />
                    <span class="truncate">{{ row.label }}</span>
                  </div>
                  <div class="mt-0.5 pl-5 font-mono text-[11px] text-muted-foreground tabular-nums">
                    目标 {{ row.wanted }}
                  </div>
                </div>
                <div class="shrink-0 text-right font-mono tabular-nums">
                  <div
                    class="text-sm font-semibold"
                    :class="row.passed ? 'text-foreground' : 'text-[var(--status-err-fg)]'"
                  >
                    {{ row.actual }}
                  </div>
                </div>
              </div>
            </div>
          </UiCard>

          <UiCard v-if="topErrors.length > 0" class="overflow-hidden">
            <div class="flex items-center justify-between px-4 pt-3.5 pb-2">
              <h2 class="text-[13px] font-semibold text-[var(--status-err-fg)]">
                异常错误汇总 ({{ topErrors.length }})
              </h2>
            </div>
            <div class="overflow-x-auto px-4 pb-3.5">
              <table class="w-full border-collapse text-left font-mono text-xs tabular-nums">
                <thead>
                  <tr class="bg-[var(--table-thead-bg)] text-[11px] text-muted-foreground">
                    <th class="rounded-l-lg px-3 py-1.5 font-sans font-medium">分类</th>
                    <th class="px-3 py-1.5 font-sans font-medium">错误信息</th>
                    <th class="px-3 py-1.5 font-medium">次数</th>
                    <th class="rounded-r-lg px-3 py-1.5 font-medium">状态码</th>
                  </tr>
                </thead>
                <tbody class="divide-y divide-border/40">
                  <tr v-for="e in topErrors" :key="`${e.error_class}|${e.error}`" class="hover:bg-[var(--row-hover)]">
                    <td class="px-3 py-2 text-foreground">{{ e.error_class }}</td>
                    <td class="max-w-md break-all px-3 py-2 text-[var(--status-err-fg)]">{{ e.error }}</td>
                    <td class="px-3 py-2">{{ e.count }}</td>
                    <td class="px-3 py-2 text-muted-foreground">
                      {{ Object.entries(e.http_status).map(([c, n]) => `${c}×${n}`).join(" ") }}
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
          </UiCard>
        </div>

        <!-- Core 2-Chart Row -->
        <ReportCoreCharts :series="lastSeries" :timeline="timeline" />

        <!-- Async Callback Reconciliation (only when configured) -->
        <ReportCallbacksSection v-if="callbacksReport" :callbacks="callbacksReport" />

        <!-- Tenant Summary Table (Mazbri borderless header + rounded thead, whisper row dividers) -->
        <UiCard v-if="realTenantRows.length > 0" class="overflow-hidden">
          <div class="flex items-center justify-between px-4 pt-3.5 pb-2">
            <h2 class="text-[13px] font-semibold text-foreground">按租户汇总</h2>
            <span class="font-mono text-[11px] text-muted-foreground tabular-nums">
              {{ realTenantRows.length }} 家租户
            </span>
          </div>
          <div class="overflow-x-auto px-4 pb-3.5">
            <table class="w-full border-collapse whitespace-nowrap text-right font-mono text-xs tabular-nums">
              <thead>
                <tr class="bg-[var(--table-thead-bg)] text-[11px] text-muted-foreground">
                  <th class="rounded-l-lg px-3 py-2 text-left font-sans font-medium">租户</th>
                  <th class="px-2.5 py-2 font-medium">请求数</th>
                  <th class="px-2.5 py-2 font-medium">失败 / 错误率</th>
                  <th class="px-2.5 py-2 font-medium">QPS</th>
                  <th class="px-2.5 py-2 font-medium">耗时 (均 / 最大)</th>
                  <th class="px-2.5 py-2 font-medium">分位 (P50 / P95 / P99)</th>
                  <th class="rounded-r-lg px-3 py-2 font-medium">报文均值 (发 / 收)</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-border/40">
                <tr v-for="t in realTenantRows" :key="t.tenant" class="transition-colors hover:bg-[var(--row-hover)]">
                  <td class="px-3 py-2 text-left font-medium text-foreground">{{ t.tenant }}</td>
                  <td class="px-2.5 py-2">{{ t.samples }}</td>
                  <td
                    class="px-2.5 py-2"
                    :class="t.failure > 0 ? 'text-[var(--status-err-fg)]' : 'text-[var(--status-ok-fg)]'"
                  >
                    {{ t.failure }} ({{ t.error_rate != null ? `${(t.error_rate * 100).toFixed(2)}%` : "0.00%" }})
                  </td>
                  <td class="px-2.5 py-2">{{ t.qps != null ? t.qps.toFixed(1) : "-" }}</td>
                  <td class="px-2.5 py-2">
                    <span class="text-foreground">{{ formatLatencyUs(t.avg_us) }}</span>
                    <span class="mx-1 text-muted-foreground">/</span>
                    <span class="text-muted-foreground">{{ formatLatencyUs(t.max_us) }}</span>
                  </td>
                  <td class="px-2.5 py-2">
                    <span class="text-muted-foreground">{{ formatLatencyUs(t.p50_us) }}</span>
                    <span class="mx-1 text-border">/</span>
                    <span>{{ formatLatencyUs(t.p95_us) }}</span>
                    <span class="mx-1 text-border">/</span>
                    <span class="font-semibold text-foreground">{{ formatLatencyUs(t.p99_us) }}</span>
                  </td>
                  <td class="px-3 py-2 text-muted-foreground">
                    {{ formatBytes(t.avg_request_bytes) }} / {{ formatBytes(t.avg_bytes) }}
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </UiCard>

        <!-- Collapsible Engineering Diagnostics Appendix (collapsed by default) -->
        <details
          :open="appendixOpen"
          class="group overflow-hidden rounded-[10px] border border-border/75 bg-card shadow-[var(--card-shadow)]"
          @toggle="onAppendixToggle"
        >
          <summary
            class="flex cursor-pointer items-center justify-between px-4 py-3 text-[13px] font-semibold text-foreground select-none transition-colors hover:bg-muted/40"
          >
            <span>工程诊断与明细（协议耗时拆解 · 样本检索 · 时间线 · 快照）</span>
            <span class="font-mono text-[11px] font-normal text-muted-foreground">
              {{ appendixOpen ? "收起" : "展开查看" }}
            </span>
          </summary>

          <div v-if="appendixOpen" class="border-t border-border">
            <div
              class="flex h-10 items-center gap-1 overflow-x-auto border-b border-border bg-surface/50 px-3 select-none"
              role="tablist"
            >
              <button
                v-for="tab in detailTabs"
                :key="tab.id"
                type="button"
                role="tab"
                :aria-selected="activeDetailTab === tab.id"
                class="relative inline-flex h-full cursor-pointer items-center gap-1.5 px-3 text-xs font-medium whitespace-nowrap transition-colors"
                :class="
                  activeDetailTab === tab.id
                    ? 'text-foreground'
                    : 'text-muted-foreground hover:text-foreground'
                "
                @click="activeDetailTab = tab.id"
              >
                <span>{{ tab.label }}</span>
                <span
                  v-if="tab.count"
                  class="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] text-foreground tabular-nums"
                >
                  {{ tab.count }}
                </span>
                <span
                  v-if="activeDetailTab === tab.id"
                  class="absolute inset-x-2 bottom-0 h-[2px] rounded-full bg-foreground"
                />
              </button>
            </div>

            <!-- Tab 1: Full Charts & Protocol Breakdown -->
            <div v-if="activeDetailTab === 'charts'" class="p-4">
              <ReportChartsGrid
                :series="lastSeries"
                :breakdown="breakdown"
                :timeline="timeline"
                :windows="windows"
                :apdex="apdex"
              />
            </div>

            <!-- Tab 2: Samples Explorer -->
            <div v-else-if="activeDetailTab === 'samples'" class="space-y-3 p-4">
              <div class="flex flex-wrap items-end gap-2.5 border-b border-border pb-3">
                <div class="space-y-1">
                  <label class="block text-[11px] font-medium text-muted-foreground">结果状态</label>
                  <UiSelect v-model="sampleFilterSuccess" size="sm" wrapper-class="w-28" aria-label="结果状态">
                    <option value="all">全部</option>
                    <option value="false">仅失败</option>
                    <option value="true">仅成功</option>
                  </UiSelect>
                </div>
                <div class="space-y-1">
                  <label class="block text-[11px] font-medium text-muted-foreground">错误分类</label>
                  <UiSelect v-model="sampleFilterErrClass" size="sm" wrapper-class="w-36" aria-label="错误分类">
                    <option value="">全部</option>
                    <option v-for="c in ERROR_CLASSES" :key="c.value" :value="c.value">
                      {{ c.label }}
                    </option>
                  </UiSelect>
                </div>
                <div class="space-y-1">
                  <label class="block text-[11px] font-medium text-muted-foreground">最低延迟 (ms)</label>
                  <UiInput
                    v-model="sampleFilterMinMs"
                    type="number"
                    min="0"
                    size="sm"
                    mono
                    placeholder="0"
                    aria-label="最低延迟"
                    class="w-24"
                  />
                </div>
                <div class="space-y-1">
                  <label class="block text-[11px] font-medium text-muted-foreground">租户</label>
                  <UiInput
                    v-model="sampleFilterTenant"
                    size="sm"
                    mono
                    placeholder="tenant-a"
                    aria-label="租户"
                    class="w-32"
                  />
                </div>
                <div class="space-y-1">
                  <label class="block text-[11px] font-medium text-muted-foreground">请求号 / 链路号</label>
                  <UiInput
                    v-model="sampleFilterId"
                    size="sm"
                    mono
                    placeholder="request_id / trace_id"
                    aria-label="请求号或链路号"
                    class="w-56"
                  />
                </div>
                <UiButton variant="outline" size="sm" :disabled="sampleLoading" @click="loadSamples('search')">
                  检索
                </UiButton>
              </div>

              <div v-if="samples.length === 0" class="py-8 text-center text-xs text-muted-foreground">
                暂无匹配样本
              </div>

              <div v-else class="overflow-x-auto">
                <table class="w-full border-collapse whitespace-nowrap text-left font-mono text-xs">
                  <thead>
                    <tr class="border-b border-border text-[11px] text-muted-foreground">
                      <th class="py-2 pr-3 font-medium">进程#序号</th>
                      <th class="py-2 pr-3 font-medium">开始时间</th>
                      <th class="py-2 pr-3 font-medium">接口</th>
                      <th class="py-2 pr-3 font-medium">状态</th>
                      <th class="py-2 pr-3 font-medium">总耗时</th>
                      <th class="py-2 pr-3 font-medium">TTFB / 传输</th>
                      <th class="py-2 pr-3 font-medium">请求 / 响应</th>
                      <th class="py-2 pr-3 font-medium">请求号 / 链路号</th>
                      <th class="py-2 font-medium">诊断</th>
                    </tr>
                  </thead>
                  <tbody class="divide-y divide-border/70">
                    <template v-for="s in samples" :key="`${s.worker}-${s.seq}`">
                      <tr
                        class="transition-colors hover:bg-accent-soft-hover"
                        :class="s.response_body ? 'cursor-pointer' : ''"
                        @click="toggleSampleBody(s)"
                      >
                        <td class="py-1.5 pr-3 text-muted-foreground tabular-nums">w{{ s.worker }}#{{ s.seq }}</td>
                        <td class="py-1.5 pr-3 text-muted-foreground tabular-nums">{{ formatSampleTime(s.start_unix_ms) }}</td>
                        <td class="py-1.5 pr-3 text-foreground">{{ s.product_name || s.product_id }}</td>
                        <td class="py-1.5 pr-3">
                          <span
                            class="font-semibold"
                            :class="s.success ? 'text-emerald-600 dark:text-emerald-400' : 'text-rose-600 dark:text-rose-400'"
                          >
                            {{ s.http_status ?? (s.success ? "成功" : "失败") }}
                          </span>
                        </td>
                        <td class="py-1.5 pr-3 text-foreground tabular-nums">{{ formatLatencyUs(s.latency_us) }}</td>
                        <td class="py-1.5 pr-3 text-muted-foreground tabular-nums">
                          {{ formatLatencyUs(s.ttfb_us) }} / {{ formatLatencyUs(s.transfer_us) }}
                          <span v-if="s.crypto_seal_us != null" class="ml-1 text-violet-600 dark:text-violet-400">
                            (密 {{ formatLatencyUs((s.crypto_seal_us ?? 0) + (s.crypto_unseal_us ?? 0)) }})
                          </span>
                        </td>
                        <td class="py-1.5 pr-3 text-muted-foreground tabular-nums">
                          {{ formatBytes(s.request_bytes) }} / {{ formatBytes(s.response_bytes) }}
                        </td>
                        <td class="py-1.5 pr-3 text-[11px] leading-tight text-muted-foreground">
                          <div class="select-all">{{ s.request_id || "-" }}</div>
                          <div class="select-all">{{ s.trace_id || "-" }}</div>
                        </td>
                        <td class="max-w-sm truncate py-1.5 text-rose-600 dark:text-rose-400">
                          <span v-if="s.response_body" class="mr-1 text-muted-foreground">
                            {{ expandedSamples.has(sampleKey(s)) ? "▾" : "▸" }}
                          </span>
                          {{ s.error_class ? `[${s.error_class}] ` : "" }}{{ s.error ?? "" }}
                        </td>
                      </tr>
                      <tr v-if="s.response_body && expandedSamples.has(sampleKey(s))">
                        <td colspan="9" class="bg-muted/30 px-3 py-2">
                          <pre class="max-h-60 overflow-auto whitespace-pre-wrap break-all text-[11px] text-foreground">{{ s.response_body }}</pre>
                        </td>
                      </tr>
                    </template>
                  </tbody>
                </table>
              </div>

              <div v-if="sampleNextCursor" class="flex justify-center pt-1">
                <UiButton variant="outline" size="xs" :disabled="sampleLoading" @click="loadSamples('more')">
                  {{ sampleLoading ? "加载中…" : "加载更多" }}
                </UiButton>
              </div>
            </div>

            <!-- Tab 3: Loop Windows -->
            <div v-else-if="activeDetailTab === 'windows'" class="overflow-x-auto p-4">
              <div v-if="windows.length === 0" class="py-6 text-center text-xs text-muted-foreground">
                无循环窗口记录
              </div>
              <table v-else class="w-full border-collapse text-left font-mono text-xs tabular-nums">
                <thead>
                  <tr class="border-b border-border text-[11px] text-muted-foreground">
                    <th class="py-2 pr-4 font-medium">轮次</th>
                    <th class="py-2 pr-4 font-medium">样本</th>
                    <th class="py-2 pr-4 font-medium">成功</th>
                    <th class="py-2 pr-4 font-medium">失败</th>
                    <th class="py-2 pr-4 font-medium">P50</th>
                    <th class="py-2 pr-4 font-medium">P95</th>
                    <th class="py-2 font-medium">P99</th>
                  </tr>
                </thead>
                <tbody class="divide-y divide-border/70">
                  <tr v-for="w in windows" :key="w.window_index">
                    <td class="py-1.5 pr-4 text-foreground">#{{ w.window_index }}</td>
                    <td class="py-1.5 pr-4 text-foreground">{{ w.samples }}</td>
                    <td class="py-1.5 pr-4 text-emerald-600 dark:text-emerald-400">{{ w.success }}</td>
                    <td class="py-1.5 pr-4 text-rose-600 dark:text-rose-400">{{ w.failure }}</td>
                    <td class="py-1.5 pr-4 text-foreground">{{ formatLatencyUs(w.p50_us) }}</td>
                    <td class="py-1.5 pr-4 text-foreground">{{ formatLatencyUs(w.p95_us) }}</td>
                    <td class="py-1.5 text-foreground">{{ formatLatencyUs(w.p99_us) }}</td>
                  </tr>
                </tbody>
              </table>
            </div>

            <!-- Tab 4: Timeline -->
            <div v-else-if="activeDetailTab === 'timeline'" class="divide-y divide-border/70 p-4 text-xs">
              <div v-if="formattedTimeline.length === 0" class="py-6 text-center text-xs text-muted-foreground">
                暂无时间线事件
              </div>
              <div
                v-for="ev in formattedTimeline"
                :key="ev.id"
                class="flex flex-wrap items-center justify-between gap-2 py-2"
              >
                <div class="min-w-0">
                  <span class="mr-3 font-medium text-foreground">{{ ev.label }}</span>
                  <span v-if="ev.detail" class="text-muted-foreground">{{ ev.detail }}</span>
                </div>
                <span class="font-mono text-muted-foreground tabular-nums">{{ ev.time }}</span>
              </div>
            </div>

            <!-- Tab 5: Redacted Snapshot -->
            <div v-else class="p-4">
              <CodeMirrorEditor
                :model-value="snapshotJson"
                language="json"
                readonly
                min-height="200px"
                max-height="440px"
              />
            </div>
          </div>
        </details>
      </template>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import {
  ArrowLeft,
  CheckCircle2,
  Download,
  FileCode2,
  GitCompare,
  Play,
  RotateCcw,
  Square,
  XCircle,
} from "lucide-vue-next";
import { api } from "../api/workspace";
import type {
  BreakdownGroup,
  ReportBreakdown,
  ReportSummary,
  RunCallbacksReport,
  RunStats,
  RunView,
  SampleCursor,
  SampleFilters,
  SampleRow,
  TimePoint,
  TimelineEvent,
  WindowRow,
} from "../api/types";
import CodeMirrorEditor from "../components/common/CodeMirrorEditor.vue";
import ReportCallbacksSection from "../components/report/ReportCallbacksSection.vue";
import ReportChartsGrid from "../components/report/ReportChartsGrid.vue";
import ReportCoreCharts from "../components/report/ReportCoreCharts.vue";
import UiBadge from "../components/ui/UiBadge.vue";
import UiButton from "../components/ui/UiButton.vue";
import UiCard from "../components/ui/UiCard.vue";
import UiInput from "../components/ui/UiInput.vue";
import UiSelect from "../components/ui/UiSelect.vue";
import { downloadBlob } from "../helpers/download";
import {
  formatBytes,
  formatLatencyUs,
  formatRunStatus,
  formatTimelineEvent,
  formatTimeMs,
  formatVerdictResult,
  runStatusBadgeVariant,
} from "../helpers/format";
import { isWindowFocused } from "../modules/activity";
import { askConfirm } from "../modules/confirm";
import { toast } from "../modules/toast";
import { openRunReplayInWorkspace } from "../stores/workspace";

const route = useRoute();
const router = useRouter();
const id = computed(() => String(route.params.id ?? ""));

const run = ref<RunView | null>(null);
const stats = ref<RunStats | null>(null);
const summary = ref<ReportSummary | null>(null);
const breakdown = ref<ReportBreakdown | null>(null);
const callbacksReport = ref<RunCallbacksReport | null>(null);
const windows = ref<WindowRow[]>([]);
const timeline = ref<TimelineEvent[]>([]);
const samples = ref<SampleRow[]>([]);
const lastSeries = ref<TimePoint[]>([]);
const sampleNextCursor = ref<SampleCursor | null>(null);
let appliedSampleFilters: SampleFilters = {};
const sampleLoading = ref(false);
const actionBusy = ref<"stop" | "resume" | "tune" | null>(null);
const exportingKind = ref<"json" | "html" | null>(null);
const replaying = ref(false);

const ERROR_CLASSES = [
  { value: "transport", label: "transport 传输" },
  { value: "business", label: "business 业务断言" },
  { value: "unexpected_accept", label: "unexpected_accept 意外放行" },
  { value: "protocol", label: "protocol 协议解析" },
  { value: "crypto", label: "crypto 加解密" },
  { value: "token_refresh", label: "token_refresh 取 token" },
  { value: "config", label: "config 配置" },
] as const;

const sampleFilterSuccess = ref<"all" | "true" | "false">("all");
const sampleFilterErrClass = ref("");
const sampleFilterMinMs = ref("");
const sampleFilterTenant = ref("");
const sampleFilterId = ref("");
const expandedSamples = ref(new Set<string>());
const tuneMode = ref<"fixed" | "random_walk" | "random_step">("fixed");
const tuneQps = ref(20);
const tuneConcurrency = ref(10);
const tuneRampSecs = ref(0);
const tuneQpsMin = ref(20);
const tuneQpsMax = ref(100);
const tuneConcMin = ref(4);
const tuneConcMax = ref(32);
const tuneIntervalSecs = ref(15);
const appendixOpen = ref(false);
let samplesLoaded = false;
const activeDetailTab = ref<
  "charts" | "samples" | "windows" | "timeline" | "snapshot"
>("charts");

function onAppendixToggle(ev: Event): void {
  appendixOpen.value = Boolean((ev.target as { open?: boolean } | null)?.open);
}

let sse: EventSource | null = null;
let pollTimer: number | null = null;
let initializedInputs = false;
let disposed = false;
let loadGeneration = 0;
let refreshInFlight: Promise<void> | null = null;
let refreshQueued = false;
let lastFullRefreshAt = 0;
const FULL_REFRESH_INTERVAL_MS = 5000;
const FALLBACK_POLL_MS = 2000;
const loadError = ref<string | null>(null);
const refreshError = ref<string | null>(null);
const SILENT = { silent: true } as const;

function isLiveStatus(status: string | undefined): boolean {
  return status === "running" || status === "stopping";
}

const isRunning = computed(() => isLiveStatus(run.value?.status));
const canResume = computed(
  () => run.value?.status === "stopped" || run.value?.status === "interrupted",
);
const snapshotJson = computed(() =>
  JSON.stringify(run.value?.snapshot ?? {}, null, 2),
);

const gatewayBaseUrl = computed(() => {
  const snap = run.value?.snapshot as
    | { target?: { gateway_base_url?: string } }
    | undefined;
  return (
    snap?.target?.gateway_base_url ||
    breakdown.value?.targets?.[0]?.gateway_base_url ||
    ""
  );
});

const apdex = computed(
  () => summary.value?.apdex ?? breakdown.value?.apdex ?? null,
);

const productRows = computed<BreakdownGroup[]>(
  () => breakdown.value?.products ?? [],
);

const totalRow = computed<BreakdownGroup | null>(() => {
  if (breakdown.value?.total) return breakdown.value.total;
  const s = stats.value;
  if (!s || s.samples === 0) return null;
  const sm = summary.value;
  return {
    product_id: "TOTAL",
    samples: s.samples,
    success: s.success,
    failure: s.failure,
    expected: s.expected,
    error_rate: s.samples > 0 ? s.failure / s.samples : 0,
    qps: sm?.achieved_qps ?? null,
    min_us: s.min_us ?? null,
    avg_us: s.avg_us ?? null,
    p50_us: s.p50_us ?? null,
    p90_us: s.p90_us ?? null,
    p95_us: s.p95_us ?? null,
    p99_us: s.p99_us ?? null,
    max_us: s.max_us ?? null,
    total_request_bytes: sm?.total_request_bytes,
    avg_request_bytes:
      sm && s.samples > 0 ? Math.round(sm.total_request_bytes / s.samples) : null,
    sent_bps: sm?.avg_request_bandwidth_bps ?? null,
    total_bytes: sm?.total_response_bytes ?? s.bytes,
    avg_bytes: sm?.avg_response_bytes ?? null,
    recv_bps: sm?.avg_bandwidth_bps ?? null,
  };
});

const realTenantRows = computed(() =>
  (breakdown.value?.tenants ?? []).filter((t) => t.tenant && t.tenant !== "(none)"),
);

const statusEntries = computed(() =>
  Object.entries(breakdown.value?.status_codes ?? {}),
);

const topErrors = computed(() => breakdown.value?.top_errors ?? []);

const integrityWarnings = computed(() => {
  const out: string[] = [];
  const d = summary.value?.data_integrity;
  if ((d?.missed_sends ?? stats.value?.missed_sends ?? 0) > 0) {
    out.push(`开环过载漏发 ${d?.missed_sends ?? stats.value?.missed_sends} 次`);
  }
  if ((d?.dropped_details ?? stats.value?.dropped_details ?? 0) > 0) {
    out.push(`明细队列丢弃 ${d?.dropped_details ?? stats.value?.dropped_details} 条`);
  }
  return out;
});

const slaRows = computed(() => {
  const v = run.value?.verdict;
  if (!v?.assert) return [];
  const failedSet = new Set((v.failed ?? []).map((f) => f.check));
  const a = v.actual;
  const defs: {
    key: string;
    label: string;
    want: number | null | undefined;
    got: number | null | undefined;
    op: string;
    unit: string;
  }[] = [
    { key: "p50_ms", label: "P50 延迟", want: v.assert.p50_ms, got: a?.p50_ms, op: "≤", unit: " ms" },
    { key: "p95_ms", label: "P95 延迟", want: v.assert.p95_ms, got: a?.p95_ms, op: "≤", unit: " ms" },
    { key: "p99_ms", label: "P99 延迟", want: v.assert.p99_ms, got: a?.p99_ms, op: "≤", unit: " ms" },
    { key: "max_ms", label: "最大延迟", want: v.assert.max_ms, got: a?.max_ms, op: "≤", unit: " ms" },
    {
      key: "max_error_rate",
      label: "错误率上限",
      want: v.assert.max_error_rate != null ? v.assert.max_error_rate * 100 : null,
      got: a?.error_rate != null ? a.error_rate * 100 : null,
      op: "≤",
      unit: "%",
    },
    {
      key: "min_qps_ratio",
      label: "QPS 达成率下限",
      want: v.assert.min_qps_ratio != null ? v.assert.min_qps_ratio * 100 : null,
      got: a?.qps_ratio != null ? a.qps_ratio * 100 : null,
      op: "≥",
      unit: "%",
    },
    {
      key: "min_callback_delivery_rate",
      label: "回调到达率下限",
      want:
        v.assert.min_callback_delivery_rate != null
          ? v.assert.min_callback_delivery_rate * 100
          : null,
      got:
        a?.callback_delivery_rate != null
          ? a.callback_delivery_rate * 100
          : null,
      op: "≥",
      unit: "%",
    },
    {
      key: "max_callback_invalid_signatures",
      label: "回调验签失败上限",
      want: v.assert.max_callback_invalid_signatures,
      got: a?.callback_invalid_signatures,
      op: "≤",
      unit: " 次",
    },
    {
      key: "callback_p95_ms",
      label: "回调 P95 延迟",
      want: v.assert.callback_p95_ms,
      got: a?.callback_p95_ms,
      op: "≤",
      unit: " ms",
    },
    {
      key: "callback_p99_ms",
      label: "回调 P99 延迟",
      want: v.assert.callback_p99_ms,
      got: a?.callback_p99_ms,
      op: "≤",
      unit: " ms",
    },
  ];
  return defs
    .filter((d) => d.want != null)
    .map((d) => ({
      key: d.key,
      label: d.label,
      wanted: `${d.op} ${Number(d.want).toFixed(2)}${d.unit}`,
      actual: d.got != null ? `${Number(d.got).toFixed(2)}${d.unit}` : "-",
      passed: !failedSet.has(d.key),
    }));
});

const formattedTimeline = computed(() =>
  timeline.value.map((ev) => {
    const formatted = formatTimelineEvent(ev.event, ev.payload);
    return {
      id: ev.id,
      label: formatted.label,
      detail: formatted.detail,
      time: formatTimeMs(ev.ts),
    };
  }),
);

const detailTabs = computed(() => [
  { id: "charts" as const, label: "全量图表与协议拆解", count: 0 },
  { id: "samples" as const, label: "样本明细", count: samples.value.length },
  { id: "windows" as const, label: "循环窗口", count: windows.value.length },
  { id: "timeline" as const, label: "事件时间线", count: timeline.value.length },
  { id: "snapshot" as const, label: "执行快照", count: 0 },
]);

const kpiCards = computed(() => {
  const s = stats.value;
  const sm = summary.value;
  const total = s?.samples ?? 0;
  const ok = s?.success ?? 0;
  const fail = s?.failure ?? 0;
  const okRate = sm?.success_rate ?? (total > 0 ? ok / total : null);
  const avgQps = sm?.achieved_qps ?? run.value?.verdict?.actual?.achieved_qps ?? null;
  const peakQps =
    sm?.peak_qps ??
    (lastSeries.value.length
      ? Math.max(...lastSeries.value.map((p) => p.samples || 0))
      : null);
  const reqBytes = sm?.total_request_bytes ?? 0;
  const respBytes = sm?.total_response_bytes ?? s?.bytes ?? 0;
  const sentRate =
    sm?.avg_request_bandwidth_bps != null
      ? `${formatBytes(sm.avg_request_bandwidth_bps)}/s`
      : "-";
  const recvRate =
    sm?.avg_bandwidth_bps != null
      ? `${formatBytes(sm.avg_bandwidth_bps)}/s`
      : "-";

  const fifthCard = callbacksReport.value
    ? (() => {
        const rec = callbacksReport.value.reconciliation;
        const sec = callbacksReport.value.security;
        const inv =
          sec.sig_invalid + sec.missing_headers + sec.timestamp_expired;
        const rate = rec.delivery_rate;
        return {
          label: "异步回调送达",
          value:
            rate != null
              ? `${rec.unique_acked}/${rec.expected_events} (${(rate * 100).toFixed(1)}%)`
              : "-",
          sub: `验签失败 ${inv} · P99 ${formatLatencyUs(callbacksReport.value.latency.delivery_lag_us.p99_us)}`,
          colorClass:
            rate != null && rate >= 0.999 && inv === 0
              ? "text-emerald-600 dark:text-emerald-400"
              : "text-rose-600 dark:text-rose-400",
        };
      })()
    : (() => {
        const vr = run.value?.verdict?.result;
        return {
          label: "验收结论",
          value:
            vr && vr !== "none"
              ? `SLA ${formatVerdictResult(vr)}`
              : formatRunStatus(run.value?.status),
          sub: `峰值并发 ${sm?.peak_in_flight ?? s?.peak_in_flight ?? 0} · ${run.value?.processes ?? 1} 进程`,
          colorClass:
            vr === "pass"
              ? "text-emerald-600 dark:text-emerald-400"
              : vr === "fail"
                ? "text-rose-600 dark:text-rose-400"
                : "text-foreground",
        };
      })();

  return [
    {
      label: "请求总数 / 成功率",
      value: `${total.toLocaleString()} · ${okRate != null ? `${(okRate * 100).toFixed(2)}%` : "-"}`,
      sub: `成功 ${ok.toLocaleString()} · 失败 ${fail}`,
      colorClass:
        fail > 0
          ? "text-rose-600 dark:text-rose-400"
          : "text-emerald-600 dark:text-emerald-400",
    },
    {
      label: "实际吞吐 (QPS)",
      value: avgQps != null ? `${avgQps.toFixed(1)} req/s` : "-",
      sub: `${sm?.qps_ratio != null ? `达成 ${(sm.qps_ratio * 100).toFixed(1)}% · ` : ""}峰值 ${peakQps ?? "-"}`,
    },
    {
      label: "响应耗时 (Avg / P95 / P99)",
      value: `${formatLatencyUs(s?.avg_us)} / ${formatLatencyUs(s?.p95_us)} / ${formatLatencyUs(s?.p99_us)}`,
      sub: `Min ${formatLatencyUs(s?.min_us)} · P50 ${formatLatencyUs(s?.p50_us)} · Max ${formatLatencyUs(s?.max_us)}`,
    },
    {
      label: "报文流量 (发送 / 接收)",
      value: `${formatBytes(reqBytes)} / ${formatBytes(respBytes)}`,
      sub: `上行 ${sentRate} · 下行 ${recvRate}`,
    },
    fifthCard,
  ];
});

function formatRate(bps?: number | null): string {
  if (bps == null) return "-";
  return `${formatBytes(bps)}/s`;
}

function formatDurationMs(ms: number): string {
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const m = Math.floor(secs / 60);
  return `${m}m ${(secs % 60).toFixed(0)}s`;
}

function sampleKey(s: SampleRow): string {
  return `${s.worker}-${s.seq}`;
}

function toggleSampleBody(s: SampleRow) {
  if (!s.response_body) return;
  const next = new Set(expandedSamples.value);
  const key = sampleKey(s);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  expandedSamples.value = next;
}

function formatSampleTime(ms: number): string {
  if (!ms) return "-";
  const d = new Date(ms);
  return `${d.toLocaleTimeString("zh-CN", { hour12: false })}.${String(d.getMilliseconds()).padStart(3, "0")}`;
}

function verdictVariant(result: string): "success" | "destructive" | "warning" {
  if (result === "pass") return "success";
  if (result === "fail") return "destructive";
  return "warning";
}

async function handleRerun(): Promise<void> {
  if (replaying.value) return;
  replaying.value = true;
  try {
    const replay = await api.getRunReplay(id.value);
    openRunReplayInWorkspace(replay);
    await router.push({ name: "workspace" });
    toast.success("已载入历史配置");
  } finally {
    replaying.value = false;
  }
}

async function refreshAll(force = false): Promise<void> {
  if (refreshInFlight) {
    if (force) refreshQueued = true;
    return refreshInFlight;
  }
  const generation = loadGeneration;
  refreshInFlight = (async () => {
    try {
      do {
        refreshQueued = false;
        await fetchAll();
      } while (refreshQueued && !disposed);
      if (generation === loadGeneration) refreshError.value = null;
    } catch (err) {
      if (!disposed && generation === loadGeneration) {
        refreshError.value = err instanceof Error ? err.message : String(err);
      }
      throw err;
    } finally {
      lastFullRefreshAt = Date.now();
      refreshInFlight = null;
    }
  })();
  return refreshInFlight;
}

async function fetchAll(): Promise<void> {
  const generation = loadGeneration;
  lastFullRefreshAt = Date.now();
  const [runData, statsData, winData, timeData, seriesData] = await Promise.all([
    api.getRun(id.value, SILENT),
    api.getRunStats(id.value, SILENT),
    api.getRunWindows(id.value, SILENT),
    api.getRunTimeline(id.value, SILENT),
    api.getRunTimeseries(id.value, SILENT),
  ]);
  if (disposed || generation !== loadGeneration) return;
  const wasLive = isLiveStatus(run.value?.status);
  run.value = runData;
  stats.value = statsData;
  windows.value = winData;
  timeline.value = timeData;

  let effectiveSeries = seriesData;
  if (!isLiveStatus(runData.status) || !summary.value) {
    try {
      const report = await api.getRunReport(id.value, SILENT);
      if (disposed || generation !== loadGeneration) return;
      if (report.timeseries?.length) effectiveSeries = report.timeseries;
      summary.value = report.summary ?? null;
      breakdown.value = report.breakdown ?? null;
      callbacksReport.value = report.callbacks ?? null;
      if (stats.value && report.percentiles) {
        stats.value = {
          ...stats.value,
          min_us: report.percentiles.min_us ?? stats.value.min_us,
          avg_us: report.percentiles.avg_us ?? stats.value.avg_us,
          stdev_us: report.percentiles.stdev_us ?? stats.value.stdev_us,
          p75_us: report.percentiles.p75_us ?? stats.value.p75_us,
          p90_us: report.percentiles.p90_us ?? stats.value.p90_us,
          p999_us: report.percentiles.p999_us ?? stats.value.p999_us,
        };
      }
    } catch {
      // Keep live stats if report is still finalizing
    }
  }
  lastSeries.value = effectiveSeries;

  if (!initializedInputs) {
    if (statsData.current_qps) tuneQps.value = statsData.current_qps;
    if (statsData.current_concurrency) tuneConcurrency.value = statsData.current_concurrency;
    const snapShape = (run.value?.snapshot as { template?: { traffic_shape?: { mode?: string; qps_min?: number; qps_max?: number; concurrency_min?: number; concurrency_max?: number; adjust_interval_secs?: number } } } | undefined)?.template?.traffic_shape;
    if (snapShape?.mode === "random_walk" || snapShape?.mode === "random_step") {
      tuneMode.value = snapShape.mode;
      if (snapShape.qps_min) tuneQpsMin.value = snapShape.qps_min;
      if (snapShape.qps_max) tuneQpsMax.value = snapShape.qps_max;
      if (snapShape.concurrency_min) tuneConcMin.value = snapShape.concurrency_min;
      if (snapShape.concurrency_max) tuneConcMax.value = snapShape.concurrency_max;
      if (snapShape.adjust_interval_secs) tuneIntervalSecs.value = snapShape.adjust_interval_secs;
    } else {
      tuneMode.value = "fixed";
      tuneQpsMin.value = Math.max(1, Math.round(tuneQps.value * 0.5));
      tuneQpsMax.value = Math.max(tuneQps.value, Math.round(tuneQps.value * 1.5));
      tuneConcMin.value = Math.max(1, Math.round(tuneConcurrency.value * 0.5));
      tuneConcMax.value = Math.max(tuneConcurrency.value, Math.round(tuneConcurrency.value * 2));
    }
    initializedInputs = true;
  }
  syncLiveStream(wasLive);
}

function syncLiveStream(wasLive: boolean): void {
  if (disposed) return;
  const live = isLiveStatus(run.value?.status);
  if (live && !sse && pollTimer === null) {
    startLiveStream();
  } else if (!live && (sse || pollTimer !== null)) {
    stopLiveStream();
  }
  if (wasLive && !live && samplesLoaded) {
    void loadSamples("reload").catch(() => {});
  }
}

function applyStatsTick(raw: string): void {
  let payload: Partial<RunStats>;
  try {
    payload = JSON.parse(raw) as Partial<RunStats>;
  } catch {
    return;
  }
  if (payload.id && payload.id !== id.value) return;
  if (stats.value) stats.value = { ...stats.value, ...payload };
  const statusChanged = Boolean(
    payload.status && run.value && payload.status !== run.value.status,
  );
  if (statusChanged) {
    void refreshAll(true).catch(() => {});
  } else if (
    !refreshInFlight &&
    Date.now() - lastFullRefreshAt >= FULL_REFRESH_INTERVAL_MS
  ) {
    void refreshAll(false).catch(() => {});
  }
}

function readSampleFilters(): SampleFilters {
  const minMs = Number(sampleFilterMinMs.value);
  return {
    success:
      sampleFilterSuccess.value === "all"
        ? undefined
        : sampleFilterSuccess.value === "true",
    error_class: sampleFilterErrClass.value || undefined,
    tenant: sampleFilterTenant.value.trim() || undefined,
    ...idFilter(sampleFilterId.value.trim()),
    min_latency_us:
      sampleFilterMinMs.value !== "" && Number.isFinite(minMs) && minMs > 0
        ? Math.round(minMs * 1000)
        : undefined,
  };
}

function idFilter(raw: string): Pick<SampleFilters, "request_id" | "trace_id"> {
  if (!raw) return {};
  return /^[0-9a-fA-F]{32}$/.test(raw) ? { trace_id: raw } : { request_id: raw };
}

let sampleRequestSeq = 0;

async function loadSamples(
  mode: "search" | "reload" | "more",
  silent = mode === "reload",
): Promise<void> {
  if (mode === "more" && !sampleNextCursor.value) return;
  if (mode === "search") appliedSampleFilters = readSampleFilters();
  const cursor = mode === "more" ? sampleNextCursor.value : null;
  const generation = loadGeneration;
  const seq = ++sampleRequestSeq;
  sampleLoading.value = true;
  try {
    const page = await api.getRunSamples(
      id.value,
      { limit: 50, ...appliedSampleFilters, ...(cursor ?? {}) },
      { silent },
    );
    if (disposed || generation !== loadGeneration || seq !== sampleRequestSeq) return;
    samplesLoaded = true;
    samples.value = mode === "more" ? [...samples.value, ...page.items] : page.items;
    sampleNextCursor.value = page.next;
  } finally {
    if (seq === sampleRequestSeq) sampleLoading.value = false;
  }
}

function stopLiveStream(): void {
  sse?.close();
  sse = null;
  if (pollTimer !== null) {
    window.clearInterval(pollTimer);
    pollTimer = null;
  }
}

function startLiveStream(): void {
  stopLiveStream();
  if (disposed || !id.value) return;
  try {
    const source = new EventSource(`/api/v1/runs/${id.value}/events`);
    sse = source;
    source.addEventListener("stats", (ev) => {
      if (isWindowFocused.value) {
        applyStatsTick(String((ev as Event & { data?: unknown }).data ?? ""));
      }
    });
    source.onerror = () => {
      if (source.readyState !== EventSource.CLOSED || sse !== source) return;
      sse = null;
      startFallbackPoll();
    };
  } catch {
    startFallbackPoll();
  }
}

function startFallbackPoll(): void {
  if (pollTimer !== null || disposed) return;
  pollTimer = window.setInterval(() => {
    if (isWindowFocused.value) void refreshAll().catch(() => {});
  }, FALLBACK_POLL_MS);
}

async function loadRun(): Promise<void> {
  if (!id.value) return;
  const generation = ++loadGeneration;
  stopLiveStream();
  initializedInputs = false;
  samplesLoaded = false;
  run.value = null;
  stats.value = null;
  summary.value = null;
  breakdown.value = null;
  callbacksReport.value = null;
  windows.value = [];
  timeline.value = [];
  samples.value = [];
  sampleNextCursor.value = null;
  expandedSamples.value = new Set();
  lastSeries.value = [];
  loadError.value = null;
  refreshError.value = null;
  try {
    const tasks: Promise<void>[] = [refreshAll(true)];
    if (appendixOpen.value && activeDetailTab.value === "samples") {
      tasks.push(loadSamples("search", true));
    }
    await Promise.all(tasks);
  } catch (err) {
    if (disposed || generation !== loadGeneration) return;
    loadError.value = err instanceof Error ? err.message : String(err);
  }
}

watch([appendixOpen, activeDetailTab], ([open, tab]) => {
  if (open && tab === "samples" && !samplesLoaded && id.value && !sampleLoading.value) {
    void loadSamples("search", true).catch(() => {});
  }
});

watch(id, () => {
  if (route.name !== "run-detail" || !route.params.id) return;
  void loadRun();
});

watch(isWindowFocused, (focused) => {
  if (focused && isRunning.value) void refreshAll(false).catch(() => {});
});

function retryRefresh(): void {
  void refreshAll(true).catch(() => {});
  if (samplesLoaded) {
    void loadSamples("reload").catch(() => {});
  }
}

async function handleStop(): Promise<void> {
  if (actionBusy.value) return;
  const confirmed = await askConfirm({
    title: "停止压测",
    description: "在途请求排空后任务将进入可续跑状态。",
    confirmText: "停止",
    variant: "destructive",
  });
  if (!confirmed) return;
  actionBusy.value = "stop";
  try {
    await api.stopRun(id.value);
    toast.info("已发送停止信号");
    await refreshAll(true).catch(() => {});
    if (samplesLoaded) {
      await loadSamples("reload").catch(() => {});
    }
  } finally {
    actionBusy.value = null;
  }
}

async function handleResume(): Promise<void> {
  if (actionBusy.value) return;
  actionBusy.value = "resume";
  try {
    await api.resumeRun(id.value);
    toast.success("已恢复运行");
    await refreshAll(true).catch(() => {});
  } finally {
    actionBusy.value = null;
  }
}

async function applyTrafficPatch(): Promise<void> {
  if (actionBusy.value) return;
  actionBusy.value = "tune";
  try {
    if (tuneMode.value === "fixed") {
      await api.patchTraffic(id.value, {
        qps: tuneQps.value,
        concurrency: tuneConcurrency.value,
        ramp_secs: tuneRampSecs.value,
      });
    } else {
      const qLo = Math.min(tuneQpsMin.value, tuneQpsMax.value);
      const qHi = Math.max(tuneQpsMin.value, tuneQpsMax.value);
      const cLo = Math.min(tuneConcMin.value, tuneConcMax.value);
      const cHi = Math.max(tuneConcMin.value, tuneConcMax.value);
      await api.patchTraffic(id.value, {
        traffic_shape: {
          mode: tuneMode.value,
          qps_min: run.value?.model === "closed_loop" ? null : qLo,
          qps_max: run.value?.model === "closed_loop" ? null : qHi,
          concurrency_min: cLo,
          concurrency_max: cHi,
          adjust_interval_secs: tuneIntervalSecs.value,
        },
      });
    }
    toast.success("流量参数已下发");
    await refreshAll(true).catch(() => {});
  } finally {
    actionBusy.value = null;
  }
}

async function togglePause(): Promise<void> {
  if (actionBusy.value) return;
  actionBusy.value = "tune";
  try {
    const nextPaused = !stats.value?.paused;
    await api.patchTraffic(id.value, {
      paused: nextPaused,
      ramp_secs: nextPaused ? 0 : tuneRampSecs.value,
    });
    toast.info(nextPaused ? "已暂停" : "已恢复");
    await refreshAll(true).catch(() => {});
  } finally {
    actionBusy.value = null;
  }
}

async function downloadReport(kind: "json" | "html"): Promise<void> {
  if (exportingKind.value) return;
  exportingKind.value = kind;
  try {
    const blob = await api.downloadReportBlob(id.value, kind);
    downloadBlob(blob, `run-${id.value}-report.${kind}`);
    toast.success(`已导出 ${kind.toUpperCase()}`);
  } finally {
    exportingKind.value = null;
  }
}

onMounted(async () => {
  await loadRun();
});

onBeforeUnmount(() => {
  disposed = true;
  stopLiveStream();
});
</script>
