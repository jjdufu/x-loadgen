<template>
  <div class="space-y-4">
    <!-- Core Model & Concurrency -->
    <div class="grid grid-cols-1 gap-4 md:grid-cols-3">
      <div class="space-y-1.5">
        <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
          发压模型
        </label>
        <UiSelect
          :model-value="config.model"
          @update:model-value="setModel"
        >
          <option value="open_loop">恒定速率 (固定 QPS)</option>
          <option value="closed_loop">并发饱和 (闭环)</option>
        </UiSelect>
      </div>

      <div v-if="config.model === 'open_loop'" class="space-y-1.5">
        <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
          目标 QPS *
        </label>
        <UiInput
          :model-value="config.qps ?? 20"
          type="number"
          min="1"
          mono
          @update:model-value="(v) => patch({ qps: Math.max(1, Number(v) || 1) })"
        />
      </div>

      <div class="space-y-1.5">
        <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
          最大并发数 *
        </label>
        <UiInput
          :model-value="config.concurrency"
          type="number"
          min="1"
          mono
          @update:model-value="(v) => patch({ concurrency: Math.max(1, Number(v) || 1) })"
        />
      </div>
    </div>

    <!-- Budget XOR: Duration vs Total Requests -->
    <div class="rounded-lg border border-border bg-surface/50 p-4 space-y-4">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="text-sm font-semibold text-foreground">
          单轮压测预算
        </span>
        <div class="inline-flex h-8 items-center rounded-md border border-border bg-muted p-0.5">
          <button
            type="button"
            class="h-full cursor-pointer rounded-md px-3 text-xs font-medium whitespace-nowrap transition-colors duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60 active:scale-[0.98]"
            :class="
              budgetKind === 'duration'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:bg-hover-bg hover:text-foreground active:bg-active-bg'
            "
            @click="switchBudget('duration')"
          >
            按持续时长
          </button>
          <button
            type="button"
            class="h-full cursor-pointer rounded-md px-3 text-xs font-medium whitespace-nowrap transition-colors duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60 active:scale-[0.98]"
            :class="
              budgetKind === 'requests'
                ? 'bg-background text-foreground shadow-sm'
                : 'text-muted-foreground hover:bg-hover-bg hover:text-foreground active:bg-active-bg'
            "
            @click="switchBudget('requests')"
          >
            按请求总数
          </button>
        </div>
      </div>

      <div class="grid grid-cols-1 gap-4 md:grid-cols-3">
        <div v-if="budgetKind === 'duration'" class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            持续时长 (秒) *
          </label>
          <UiInput
            :model-value="config.duration_secs ?? 10"
            type="number"
            min="1"
            mono
            @update:model-value="
              (v) =>
                patch({
                  duration_secs: Math.max(1, Number(v) || 1),
                  requests: null,
                })
            "
          />
        </div>
        <div v-else class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            请求总数 *
          </label>
          <UiInput
            :model-value="config.requests ?? 100"
            type="number"
            min="1"
            mono
            @update:model-value="
              (v) =>
                patch({
                  requests: Math.max(1, Number(v) || 1),
                  duration_secs: null,
                })
            "
          />
        </div>

        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            预热时长 (秒)
          </label>
          <UiInput
            :model-value="config.warmup_secs"
            type="number"
            min="0"
            mono
            @update:model-value="(v) => patch({ warmup_secs: Math.max(0, Number(v) || 0) })"
          />
        </div>

        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            线性爬坡 (秒)
          </label>
          <UiInput
            :model-value="config.ramp_secs"
            type="number"
            min="0"
            mono
            :disabled="rampStages.length > 0"
            @update:model-value="updateLinearRampSecs"
          />
        </div>
      </div>

      <!-- Optional linear start bounds & multi-stage startup ramp -->
      <div class="space-y-3 border-t border-border/70 pt-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="text-xs font-medium text-muted-foreground">
            启动爬坡
          </span>
          <div class="inline-flex h-7 items-center rounded-md border border-border bg-muted p-0.5 text-xs">
            <button
              type="button"
              class="h-full cursor-pointer rounded px-2.5 font-medium whitespace-nowrap transition-colors"
              :class="
                rampStages.length === 0
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:bg-hover-bg hover:text-foreground'
              "
              @click="switchRampKind('linear')"
            >
              线性
            </button>
            <button
              type="button"
              class="h-full cursor-pointer rounded px-2.5 font-medium whitespace-nowrap transition-colors"
              :class="
                rampStages.length > 0
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:bg-hover-bg hover:text-foreground'
              "
              @click="switchRampKind('stages')"
            >
              阶梯
            </button>
          </div>
        </div>

        <div
          v-if="rampStages.length === 0 && config.ramp_secs > 0"
          class="grid grid-cols-1 gap-4 md:grid-cols-2"
        >
          <div v-if="config.model === 'open_loop'" class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              起始 QPS
            </label>
            <UiInput
              :model-value="config.ramp_from_qps ?? ''"
              type="number"
              min="0"
              mono
              placeholder="0"
              @update:model-value="
                (v) =>
                  patch({
                    ramp_from_qps: v === '' || v === null ? null : Math.max(0, Number(v) || 0),
                  })
              "
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              起始并发
            </label>
            <UiInput
              :model-value="config.ramp_from_concurrency ?? ''"
              type="number"
              min="1"
              mono
              placeholder="1"
              @update:model-value="
                (v) =>
                  patch({
                    ramp_from_concurrency:
                      v === '' || v === null ? null : Math.max(1, Number(v) || 1),
                  })
              "
            />
          </div>
        </div>

        <div v-else-if="rampStages.length > 0" class="space-y-2">
          <div
            v-for="(stage, idx) in rampStages"
            :key="idx"
            class="grid grid-cols-2 items-end gap-2 md:grid-cols-5"
          >
            <div v-if="config.model === 'open_loop'" class="space-y-1">
              <label class="block text-[11px] font-medium text-muted-foreground">目标 QPS</label>
              <UiInput
                :model-value="stage.qps ?? 100"
                type="number"
                min="1"
                size="sm"
                mono
                placeholder="150"
                @update:model-value="(v) => updateRampStage(idx, { qps: Math.max(1, Number(v) || 1) })"
              />
            </div>
            <div class="space-y-1">
              <label class="block text-[11px] font-medium text-muted-foreground">并发</label>
              <UiInput
                :model-value="stage.concurrency ?? ''"
                type="number"
                min="1"
                size="sm"
                mono
                placeholder="60"
                @update:model-value="
                  (v) =>
                    updateRampStage(idx, {
                      concurrency: v === '' || v === null ? null : Math.max(1, Number(v) || 1),
                    })
                "
              />
            </div>
            <div class="space-y-1">
              <label class="block text-[11px] font-medium text-muted-foreground">时长 (秒)</label>
              <UiInput
                :model-value="stage.duration_secs"
                type="number"
                min="1"
                size="sm"
                mono
                placeholder="5"
                @update:model-value="
                  (v) => updateRampStage(idx, { duration_secs: Math.max(1, Number(v) || 1) })
                "
              />
            </div>
            <div class="space-y-1">
              <label class="block text-[11px] font-medium text-muted-foreground">过渡 (秒)</label>
              <UiInput
                :model-value="stage.ramp_secs ?? 0"
                type="number"
                min="0"
                size="sm"
                mono
                placeholder="0"
                @update:model-value="
                  (v) => updateRampStage(idx, { ramp_secs: Math.max(0, Number(v) || 0) })
                "
              />
            </div>
            <div>
              <UiButton
                type="button"
                variant="outline"
                size="sm"
                class="w-full"
                @click="removeRampStage(idx)"
              >
                移除
              </UiButton>
            </div>
          </div>
          <div class="flex items-center justify-between pt-1">
            <UiButton type="button" variant="outline" size="xs" @click="addRampStage">
              添加阶段
            </UiButton>
            <span class="font-mono text-[11px] text-muted-foreground tabular-nums">
              {{ rampStages.length }} 阶 · {{ rampStagesTotalSecs }}s
            </span>
          </div>
        </div>
      </div>
    </div>

    <!-- Advanced Multi-Process, Loop & Timeouts -->
    <details class="group rounded-lg border border-border bg-card">
      <summary
        class="flex cursor-pointer items-center justify-between px-4 py-3 text-sm font-medium text-foreground select-none"
      >
        <span>集群进程、循环与超时配置</span>
        <span class="font-mono text-xs text-muted-foreground tabular-nums">
          {{ config.processes }} 进程 · 超时 {{ config.timeout_secs }}s
        </span>
      </summary>
      <div class="space-y-4 border-t border-border p-4">
        <div class="grid grid-cols-2 gap-4 md:grid-cols-4">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              工作进程数 (1–64)
            </label>
            <UiInput
              :model-value="config.processes"
              type="number"
              min="1"
              max="64"
              mono
              @update:model-value="
                (v) => patch({ processes: Math.min(64, Math.max(1, Number(v) || 1)) })
              "
            />
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              QPS 分配模式
            </label>
            <UiSelect
              :model-value="config.qps_mode"
              @update:model-value="(v) => patch({ qps_mode: v })"
            >
              <option value="total">全局均摊</option>
              <option value="per_process">每进程独立</option>
            </UiSelect>
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              请求超时 (秒)
            </label>
            <UiInput
              :model-value="config.timeout_secs"
              type="number"
              min="1"
              mono
              @update:model-value="(v) => patch({ timeout_secs: Math.max(1, Number(v) || 30) })"
            />
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              连接超时 (秒)
            </label>
            <UiInput
              :model-value="config.connect_timeout_secs"
              type="number"
              min="1"
              mono
              @update:model-value="
                (v) => patch({ connect_timeout_secs: Math.max(1, Number(v) || 5) })
              "
            />
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-6 pt-1">
          <label class="inline-flex cursor-pointer items-center gap-2.5 text-sm text-foreground">
            <UiSwitch
              :model-value="config.loop_enabled"
              @update:model-value="toggleLoopEnabled"
            />
            <span>启用多轮循环压测</span>
          </label>
          <label class="inline-flex cursor-pointer items-center gap-2.5 text-sm text-foreground">
            <UiSwitch
              :model-value="config.include_request_id"
              @update:model-value="(v) => patch({ include_request_id: v })"
            />
            <span>发送 X-Request-Id（UUIDv7 流水号）</span>
          </label>
          <label class="inline-flex cursor-pointer items-center gap-2.5 text-sm text-foreground">
            <UiSwitch
              :model-value="config.trace_sampled"
              @update:model-value="(v) => patch({ trace_sampled: v })"
            />
            <span>traceparent 采样（flags 01，默认 00 不采样）</span>
          </label>
        </div>

        <div v-if="config.loop_enabled" class="grid grid-cols-1 gap-4 md:grid-cols-2">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              循环轮数（留空不限轮数）
            </label>
            <UiInput
              :model-value="config.rounds ?? ''"
              type="number"
              min="1"
              mono
              placeholder="不限轮数"
              @update:model-value="
                (v) =>
                  patch({
                    rounds: v ? Math.max(1, Number(v)) : null,
                  })
              "
            />
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              轮间间隔 (秒)
            </label>
            <UiInput
              :model-value="config.loop_interval_secs"
              type="number"
              min="0"
              mono
              @update:model-value="
                (v) => patch({ loop_interval_secs: Math.max(0, Number(v) || 0) })
              "
            />
          </div>
        </div>
      </div>
    </details>

    <!-- Dynamic Traffic Shaping & Weighted Random Selection -->
    <details class="group rounded-lg border border-border bg-card">
      <summary
        class="flex cursor-pointer items-center justify-between px-4 py-3 text-sm font-medium text-foreground select-none"
      >
        <span>随机选路与流量波动</span>
        <span class="font-mono text-xs text-muted-foreground tabular-nums">
          {{ simulationSummary }}
        </span>
      </summary>
      <div class="space-y-4 border-t border-border p-4">
        <div class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-4">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              接口选路
            </label>
            <UiSelect
              :model-value="config.request_selection ?? 'weighted_deterministic'"
              @update:model-value="(v) => patch({ request_selection: v })"
            >
              <option value="weighted_deterministic">确定性加权</option>
              <option value="weighted_random">随机加权</option>
              <option value="uniform_random">等权随机</option>
              <option value="round_robin">顺序轮询</option>
            </UiSelect>
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              租户选路
            </label>
            <UiSelect
              :model-value="config.tenant_selection ?? 'weighted_deterministic'"
              @update:model-value="(v) => patch({ tenant_selection: v })"
            >
              <option value="weighted_deterministic">确定性加权</option>
              <option value="weighted_random">随机加权</option>
              <option value="uniform_random">等权随机</option>
              <option value="round_robin">顺序轮询</option>
            </UiSelect>
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              波动模式
            </label>
            <UiSelect
              :model-value="trafficShape.mode"
              @update:model-value="setTrafficShapeMode"
            >
              <option value="fixed">固定流量</option>
              <option value="random_walk">随机游走</option>
              <option value="random_step">随机跳变</option>
            </UiSelect>
          </div>

          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              到达分布
            </label>
            <UiSelect
              :model-value="trafficShape.arrival ?? 'uniform'"
              @update:model-value="(v) => patchShape({ arrival: v })"
            >
              <option value="uniform">均匀节拍</option>
              <option value="poisson">泊松随机</option>
            </UiSelect>
          </div>
        </div>

        <div
          v-if="trafficShape.mode !== 'fixed'"
          class="grid grid-cols-2 gap-4 md:grid-cols-3 lg:grid-cols-4"
        >
          <div v-if="config.model === 'open_loop'" class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              QPS 下限
            </label>
            <UiInput
              :model-value="trafficShape.qps_min ?? ''"
              type="number"
              min="1"
              mono
              placeholder="20"
              @update:model-value="(v) => patchShape({ qps_min: v ? Math.max(1, Number(v)) : null })"
            />
          </div>
          <div v-if="config.model === 'open_loop'" class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              QPS 上限
            </label>
            <UiInput
              :model-value="trafficShape.qps_max ?? ''"
              type="number"
              min="1"
              mono
              placeholder="200"
              @update:model-value="(v) => patchShape({ qps_max: v ? Math.max(1, Number(v)) : null })"
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              并发下限
            </label>
            <UiInput
              :model-value="trafficShape.concurrency_min ?? ''"
              type="number"
              min="1"
              mono
              placeholder="8"
              @update:model-value="
                (v) => patchShape({ concurrency_min: v ? Math.max(1, Number(v)) : null })
              "
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              并发上限
            </label>
            <UiInput
              :model-value="trafficShape.concurrency_max ?? ''"
              type="number"
              min="1"
              mono
              placeholder="64"
              @update:model-value="
                (v) => patchShape({ concurrency_max: v ? Math.max(1, Number(v)) : null })
              "
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              重抽周期 (秒)
            </label>
            <UiInput
              :model-value="trafficShape.adjust_interval_secs ?? 15"
              type="number"
              min="1"
              max="3600"
              mono
              placeholder="15"
              @update:model-value="
                (v) => patchShape({ adjust_interval_secs: Math.max(1, Number(v) || 15) })
              "
            />
          </div>
          <div v-if="trafficShape.mode === 'random_walk'" class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              单步幅度 (%)
            </label>
            <UiInput
              :model-value="trafficShape.max_step_pct ?? 25"
              type="number"
              min="1"
              max="100"
              mono
              placeholder="25"
              @update:model-value="
                (v) =>
                  patchShape({ max_step_pct: Math.min(100, Math.max(1, Number(v) || 25)) })
              "
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              突发概率 (0–1)
            </label>
            <UiInput
              :model-value="trafficShape.spike_prob ?? 0"
              type="number"
              min="0"
              max="1"
              step="0.05"
              mono
              placeholder="0.05"
              @update:model-value="
                (v) =>
                  patchShape({ spike_prob: Math.min(1, Math.max(0, Number(v) || 0)) })
              "
            />
          </div>
        </div>

        <div
          v-if="config.model === 'closed_loop'"
          class="grid grid-cols-2 gap-4 md:grid-cols-4"
        >
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              思考下限 (ms)
            </label>
            <UiInput
              :model-value="trafficShape.think_time_min_ms ?? ''"
              type="number"
              min="0"
              max="60000"
              mono
              placeholder="20"
              @update:model-value="
                (v) => patchShape({ think_time_min_ms: v !== '' ? Math.max(0, Number(v)) : null })
              "
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              思考上限 (ms)
            </label>
            <UiInput
              :model-value="trafficShape.think_time_max_ms ?? ''"
              type="number"
              min="0"
              max="60000"
              mono
              placeholder="200"
              @update:model-value="
                (v) => patchShape({ think_time_max_ms: v !== '' ? Math.max(0, Number(v)) : null })
              "
            />
          </div>
        </div>
      </div>
    </details>

    <!-- Long-Run Guard & Detail Sampling -->
    <details class="group rounded-lg border border-border bg-card">
      <summary
        class="flex cursor-pointer items-center justify-between px-4 py-3 text-sm font-medium text-foreground select-none"
      >
        <span>长跑采样与熔断保护</span>
        <span class="font-mono text-xs text-muted-foreground tabular-nums">
          {{ guardSummary }}
        </span>
      </summary>
      <div class="grid grid-cols-2 gap-4 border-t border-border p-4 md:grid-cols-3">
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            成功采样率 (0–1)
          </label>
          <UiInput
            :model-value="config.detail_sample_rate ?? ''"
            type="number"
            min="0.01"
            max="1"
            step="0.05"
            mono
            placeholder="1.0"
            @update:model-value="
              (v) =>
                patch({
                  detail_sample_rate: v
                    ? Math.min(1, Math.max(0.001, Number(v)))
                    : null,
                })
            "
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            明细保留上限
          </label>
          <UiInput
            :model-value="config.detail_retain_rows ?? ''"
            type="number"
            min="1"
            mono
            placeholder="200000"
            @update:model-value="
              (v) =>
                patch({
                  detail_retain_rows: v ? Math.max(1, Number(v)) : null,
                })
            "
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            熔断错误率 (0–1)
          </label>
          <UiInput
            :model-value="config.guard?.max_error_rate ?? ''"
            type="number"
            min="0.01"
            max="1"
            step="0.05"
            mono
            placeholder="0.2"
            @update:model-value="
              (v) =>
                patchGuard({
                  max_error_rate: v
                    ? Math.min(1, Math.max(0.001, Number(v)))
                    : null,
                })
            "
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            状态码触发
          </label>
          <UiInput
            :model-value="guardStatusesText"
            mono
            placeholder="402, 503"
            @update:model-value="updateGuardStatuses"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            监控窗口 (秒)
          </label>
          <UiInput
            :model-value="config.guard?.window_secs ?? 30"
            type="number"
            min="5"
            max="3600"
            mono
            placeholder="30"
            @update:model-value="
              (v) => patchGuard({ window_secs: Math.max(5, Number(v) || 30) })
            "
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            熔断动作
          </label>
          <UiSelect
            :model-value="config.guard?.action ?? 'pause'"
            @update:model-value="(v) => patchGuard({ action: v })"
          >
            <option value="pause">暂停发压</option>
            <option value="stop">停止任务</option>
          </UiSelect>
        </div>
      </div>
    </details>

    <!-- Callback Binding -->
    <details class="group rounded-lg border border-border bg-card">
      <summary
        class="flex cursor-pointer items-center justify-between px-4 py-3 text-sm font-medium text-foreground select-none"
      >
        <span>异步回调对账</span>
        <span class="font-mono text-xs text-muted-foreground tabular-nums">
          {{ selectedCallbackIds.length ? `${selectedCallbackIds.length} 端点 · 冷却 ${drainTimeoutSecs}s` : "未启用" }}
        </span>
      </summary>
      <div class="space-y-4 border-t border-border p-4">
        <div v-if="callbackEndpoints.length === 0" class="text-xs text-muted-foreground">
          暂无回调端点
        </div>
        <div v-else class="space-y-2">
          <div class="text-xs font-medium text-muted-foreground">接收端点</div>
          <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <label
              v-for="ep in callbackEndpoints"
              :key="ep.id"
              class="flex cursor-pointer items-center justify-between gap-2 rounded-md border border-border bg-surface/50 px-3 py-2 text-xs"
            >
              <span class="flex min-w-0 items-center gap-2">
                <input
                  type="checkbox"
                  :checked="selectedCallbackIds.includes(ep.id)"
                  class="h-3.5 w-3.5 cursor-pointer rounded border-input accent-foreground"
                  @change="toggleCallbackEndpoint(ep.id)"
                />
                <span class="truncate font-medium text-foreground">{{ ep.name }}</span>
              </span>
              <span class="shrink-0 font-mono text-[11px] text-muted-foreground">
                {{ ep.slug }}
              </span>
            </label>
          </div>
        </div>

        <div v-if="selectedCallbackIds.length > 0" class="grid grid-cols-1 gap-4 md:grid-cols-2">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              产品过滤 (逗号分隔)
            </label>
            <UiInput
              :model-value="callbackProductsText"
              mono
              placeholder="30000101, 30000102"
              @update:model-value="updateCallbackProducts"
            />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
              冷却窗口 (秒)
            </label>
            <UiInput
              :model-value="drainTimeoutSecs"
              type="number"
              min="1"
              max="300"
              mono
              @update:model-value="updateDrainTimeout"
            />
          </div>
        </div>
      </div>
    </details>

    <!-- SLA Assertions -->
    <details class="group rounded-lg border border-border bg-card">
      <summary
        class="flex cursor-pointer items-center justify-between px-4 py-3 text-sm font-medium text-foreground select-none"
      >
        <span>SLA 判定阈值（可选）</span>
        <span class="text-xs text-muted-foreground">
          p95 / p99 / 错误率 / QPS / 回调
        </span>
      </summary>
      <div class="grid grid-cols-2 gap-4 border-t border-border p-4 md:grid-cols-3">
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            p50 上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.p50_ms ?? ''"
            type="number"
            min="0"
            step="0.1"
            mono
            placeholder="50"
            @update:model-value="(v) => patchAssert('p50_ms', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            p95 上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.p95_ms ?? ''"
            type="number"
            min="0"
            step="0.1"
            mono
            placeholder="100"
            @update:model-value="(v) => patchAssert('p95_ms', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            p99 上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.p99_ms ?? ''"
            type="number"
            min="0"
            step="0.1"
            mono
            placeholder="250"
            @update:model-value="(v) => patchAssert('p99_ms', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            最大错误率 (0–1)
          </label>
          <UiInput
            :model-value="assertSpec?.max_error_rate ?? ''"
            type="number"
            min="0"
            max="1"
            step="0.001"
            mono
            placeholder="0.01"
            @update:model-value="(v) => patchAssert('max_error_rate', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            最低 QPS 达成率 (0–1)
          </label>
          <UiInput
            :model-value="assertSpec?.min_qps_ratio ?? ''"
            type="number"
            min="0"
            max="1"
            step="0.05"
            mono
            placeholder="0.9"
            @update:model-value="(v) => patchAssert('min_qps_ratio', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            Max 延迟上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.max_ms ?? ''"
            type="number"
            min="0"
            step="1"
            mono
            placeholder="1000"
            @update:model-value="(v) => patchAssert('max_ms', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            回调到达率下限 (0–1)
          </label>
          <UiInput
            :model-value="assertSpec?.min_callback_delivery_rate ?? ''"
            type="number"
            min="0"
            max="1"
            step="0.01"
            mono
            placeholder="1.0"
            @update:model-value="(v) => patchAssert('min_callback_delivery_rate', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            回调验签失败上限
          </label>
          <UiInput
            :model-value="assertSpec?.max_callback_invalid_signatures ?? ''"
            type="number"
            min="0"
            step="1"
            mono
            placeholder="0"
            @update:model-value="(v) => patchAssert('max_callback_invalid_signatures', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            回调 P95 上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.callback_p95_ms ?? ''"
            type="number"
            min="0"
            step="1"
            mono
            placeholder="2000"
            @update:model-value="(v) => patchAssert('callback_p95_ms', v)"
          />
        </div>
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground whitespace-nowrap">
            回调 P99 上限 (ms)
          </label>
          <UiInput
            :model-value="assertSpec?.callback_p99_ms ?? ''"
            type="number"
            min="0"
            step="1"
            mono
            placeholder="5000"
            @update:model-value="(v) => patchAssert('callback_p99_ms', v)"
          />
        </div>
      </div>
    </details>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api } from "../../api/workspace";
import type {
  AssertSpec,
  CallbackEndpointView,
  LoadConfig,
  RampStageSpec,
  SafetyGuardSpec,
  TrafficShapeSpec,
} from "../../api/types";
import UiButton from "../ui/UiButton.vue";
import UiInput from "../ui/UiInput.vue";
import UiSelect from "../ui/UiSelect.vue";
import UiSwitch from "../ui/UiSwitch.vue";

const props = defineProps<{
  modelValue: LoadConfig;
  assertSpec?: AssertSpec | null;
}>();

const emit = defineEmits<{
  "update:modelValue": [value: LoadConfig];
  "update:assertSpec": [value: AssertSpec | null];
}>();

const config = computed(() => props.modelValue);
const callbackEndpoints = ref<CallbackEndpointView[]>([]);

onMounted(() => {
  void api
    .listCallbackEndpoints()
    .then((rows) => {
      callbackEndpoints.value = rows;
    })
    .catch(() => {});
});

const selectedCallbackIds = computed(
  () => config.value.callbacks?.endpoint_ids ?? [],
);
const drainTimeoutSecs = computed(
  () => config.value.callbacks?.drain_timeout_secs ?? 15,
);
const callbackProductsText = computed(() =>
  (config.value.callbacks?.product_ids ?? []).join(", "),
);

function toggleCallbackEndpoint(id: string): void {
  const prev = selectedCallbackIds.value;
  const nextIds = prev.includes(id)
    ? prev.filter((x) => x !== id)
    : [...prev, id];
  if (nextIds.length === 0) {
    patch({ callbacks: null });
  } else {
    patch({
      callbacks: {
        endpoint_ids: nextIds,
        product_ids: config.value.callbacks?.product_ids ?? [],
        drain_timeout_secs: drainTimeoutSecs.value,
      },
    });
  }
}

function updateCallbackProducts(raw: string): void {
  if (selectedCallbackIds.value.length === 0) return;
  const productIds = raw
    .split(/[\s,，]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  patch({
    callbacks: {
      endpoint_ids: selectedCallbackIds.value,
      product_ids: productIds,
      drain_timeout_secs: drainTimeoutSecs.value,
    },
  });
}

function updateDrainTimeout(raw: string): void {
  if (selectedCallbackIds.value.length === 0) return;
  const secs = Math.min(300, Math.max(1, Number(raw) || 15));
  patch({
    callbacks: {
      endpoint_ids: selectedCallbackIds.value,
      product_ids: config.value.callbacks?.product_ids ?? [],
      drain_timeout_secs: secs,
    },
  });
}

const budgetKind = computed<"duration" | "requests">(() =>
  config.value.requests !== null && config.value.requests !== undefined
    ? "requests"
    : "duration",
);

const rampStages = computed<RampStageSpec[]>(() => config.value.ramp_stages ?? []);
const rampStagesTotalSecs = computed(() =>
  rampStages.value.reduce((acc, s) => acc + Math.max(0, Number(s.duration_secs) || 0), 0),
);

function updateLinearRampSecs(raw: string | number): void {
  const secs = Math.max(0, Number(raw) || 0);
  patch({
    ramp_secs: secs,
    ...(secs === 0 ? { ramp_from_qps: null, ramp_from_concurrency: null } : {}),
  });
}

function switchRampKind(kind: "linear" | "stages"): void {
  if (kind === "linear") {
    patch({ ramp_stages: [] });
    return;
  }
  if (rampStages.value.length > 0) return;
  const targetQps = config.value.qps ?? 100;
  const targetConc = config.value.concurrency || 10;
  const first: RampStageSpec = {
    qps: config.value.model === "open_loop" ? Math.max(1, Math.round(targetQps * 0.25)) : null,
    concurrency: Math.max(1, Math.round(targetConc * 0.25)),
    duration_secs: 5,
    ramp_secs: 0,
  };
  const second: RampStageSpec = {
    qps: config.value.model === "open_loop" ? targetQps : null,
    concurrency: targetConc,
    duration_secs: 5,
    ramp_secs: 0,
  };
  patch({
    ramp_secs: 0,
    ramp_from_qps: null,
    ramp_from_concurrency: null,
    ramp_stages: [first, second],
  });
}

function addRampStage(): void {
  const prev = rampStages.value[rampStages.value.length - 1];
  const next: RampStageSpec = {
    qps:
      config.value.model === "open_loop"
        ? (prev?.qps ?? config.value.qps ?? 100)
        : null,
    concurrency: prev?.concurrency ?? config.value.concurrency,
    duration_secs: prev?.duration_secs ?? 5,
    ramp_secs: 0,
  };
  patch({ ramp_stages: [...rampStages.value, next] });
}

function updateRampStage(idx: number, partial: Partial<RampStageSpec>): void {
  const list = rampStages.value.map((s, i) => (i === idx ? { ...s, ...partial } : s));
  patch({ ramp_stages: list });
}

function removeRampStage(idx: number): void {
  const list = rampStages.value.filter((_, i) => i !== idx);
  patch({ ramp_stages: list });
}

const trafficShape = computed<TrafficShapeSpec>(
  () =>
    config.value.traffic_shape ?? {
      mode: "fixed",
      qps_min: null,
      qps_max: null,
      concurrency_min: null,
      concurrency_max: null,
      adjust_interval_secs: 15,
      max_step_pct: 25,
      spike_prob: 0,
      arrival: "uniform",
      think_time_min_ms: null,
      think_time_max_ms: null,
    },
);

const simulationSummary = computed(() => {
  const mode = trafficShape.value.mode;
  const parts: string[] = [];
  if (mode === "random_walk") parts.push("随机游走");
  else if (mode === "random_step") parts.push("随机跳变");
  else parts.push("固定");
  if (trafficShape.value.arrival === "poisson") parts.push("泊松");
  if (config.value.request_selection && config.value.request_selection !== "weighted_deterministic") {
    parts.push(config.value.request_selection === "weighted_random" ? "随机加权" : config.value.request_selection === "uniform_random" ? "等权随机" : "轮询");
  }
  return parts.join(" · ");
});

const guardSummary = computed(() => {
  const parts: string[] = [];
  if (config.value.detail_sample_rate && config.value.detail_sample_rate < 1) {
    parts.push(`采样 ${Math.round(config.value.detail_sample_rate * 100)}%`);
  }
  if (config.value.guard?.max_error_rate || (config.value.guard?.stop_on_statuses?.length ?? 0) > 0) {
    parts.push(config.value.guard?.action === "stop" ? "熔断停止" : "熔断暂停");
  }
  return parts.length ? parts.join(" · ") : "默认";
});

const guardStatusesText = computed(() =>
  (config.value.guard?.stop_on_statuses ?? []).join(", "),
);

function toggleLoopEnabled(enabled: boolean): void {
  const updates: Partial<LoadConfig> = { loop_enabled: enabled };
  if (enabled && !config.value.detail_retain_rows) {
    updates.detail_retain_rows = 200_000;
  }
  patch(updates);
}

function patchShape(partial: Partial<TrafficShapeSpec>): void {
  const next: TrafficShapeSpec = { ...trafficShape.value, ...partial };
  const isEmpty =
    next.mode === "fixed" &&
    (next.arrival ?? "uniform") === "uniform" &&
    next.think_time_min_ms == null &&
    next.think_time_max_ms == null;
  patch({ traffic_shape: isEmpty ? null : next });
}

function setTrafficShapeMode(mode: string): void {
  if (mode === "fixed") {
    patchShape({ mode: "fixed" });
    return;
  }
  const baseQps = config.value.qps ?? 50;
  const baseConc = config.value.concurrency || 16;
  patchShape({
    mode,
    qps_min:
      config.value.model === "open_loop"
        ? (trafficShape.value.qps_min ?? Math.max(1, Math.round(baseQps * 0.5)))
        : null,
    qps_max:
      config.value.model === "open_loop"
        ? (trafficShape.value.qps_max ?? Math.max(baseQps, Math.round(baseQps * 1.5)))
        : null,
    concurrency_min:
      trafficShape.value.concurrency_min ?? Math.max(1, Math.round(baseConc * 0.5)),
    concurrency_max:
      trafficShape.value.concurrency_max ?? Math.max(baseConc, Math.round(baseConc * 2)),
  });
}

function patchGuard(partial: Partial<SafetyGuardSpec>): void {
  const next: SafetyGuardSpec = {
    window_secs: 30,
    min_samples: 20,
    status_threshold: 10,
    action: "pause",
    ...(config.value.guard ?? {}),
    ...partial,
  };
  const empty =
    !next.max_error_rate && (!next.stop_on_statuses || next.stop_on_statuses.length === 0);
  patch({ guard: empty ? null : next });
}

function updateGuardStatuses(raw: string): void {
  const codes = raw
    .split(/[\s,，]+/)
    .map((s) => Number(s.trim()))
    .filter((n) => Number.isInteger(n) && n >= 100 && n <= 599);
  patchGuard({ stop_on_statuses: codes });
}

function patch(partial: Partial<LoadConfig>): void {
  emit("update:modelValue", { ...config.value, ...partial });
}

function setModel(nextModel: string): void {
  if (nextModel === "closed_loop") {
    patch({ model: "closed_loop", qps: null });
  } else {
    patch({ model: "open_loop", qps: config.value.qps ?? 20 });
  }
}

function switchBudget(kind: "duration" | "requests"): void {
  if (kind === "duration") {
    patch({
      duration_secs: config.value.duration_secs ?? 10,
      requests: null,
    });
  } else {
    patch({
      requests: config.value.requests ?? 200,
      duration_secs: null,
    });
  }
}

function patchAssert(field: keyof AssertSpec, raw: string): void {
  const next: AssertSpec = { ...(props.assertSpec ?? {}) };
  const trimmed = raw.trim();
  if (trimmed === "") {
    delete next[field];
  } else {
    next[field] = Number(trimmed);
  }
  const hasAny = Object.values(next).some(
    (v) => v !== null && v !== undefined && !Number.isNaN(v),
  );
  emit("update:assertSpec", hasAny ? next : null);
}
</script>
