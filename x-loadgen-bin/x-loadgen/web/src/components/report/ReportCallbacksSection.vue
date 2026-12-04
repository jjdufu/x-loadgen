<template>
  <UiCard v-if="callbacks" class="space-y-5 p-4 sm:p-5">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-sm font-semibold text-foreground">异步回调对账</h2>
        <UiBadge
          v-for="ep in callbacks.endpoints"
          :key="ep.id"
          variant="outline"
          class="font-mono text-[11px]"
        >
          {{ ep.slug }} ({{ ep.protocol }})
        </UiBadge>
      </div>
      <div class="flex flex-wrap items-center gap-3 font-mono text-xs text-muted-foreground tabular-nums">
        <span>冷却耗时 {{ callbacks.drain.elapsed_ms ?? 0 }} ms</span>
        <UiBadge :variant="callbacks.drain.timed_out ? 'warning' : 'success'">
          {{ callbacks.drain.timed_out ? "冷却超时" : "冷却完成" }}
        </UiBadge>
      </div>
    </div>

    <!-- KPI Cards -->
    <div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-6">
      <div
        v-for="card in kpiCards"
        :key="card.label"
        class="min-w-0 space-y-1 rounded-lg border border-border bg-surface/50 p-3"
      >
        <div class="truncate text-xs text-muted-foreground">{{ card.label }}</div>
        <div
          class="truncate font-mono text-base font-semibold tabular-nums"
          :class="card.colorClass ?? 'text-foreground'"
        >
          {{ card.value }}
        </div>
        <div v-if="card.sub" class="truncate font-mono text-[11px] text-muted-foreground tabular-nums">
          {{ card.sub }}
        </div>
      </div>
    </div>

    <!-- Dual-Axis Forward vs Callback Trend -->
    <div v-if="callbacks.timeseries.length > 0" class="space-y-2">
      <div class="text-xs font-medium text-muted-foreground">
        正向吞吐 vs 回调到达与 P95 延迟
      </div>
      <div ref="chartEl" class="h-64 w-full" />
    </div>

    <!-- 3 Latency Quantiles Table -->
    <div class="overflow-x-auto">
      <div class="mb-2 text-xs font-medium text-muted-foreground">回调延迟分位</div>
      <table class="w-full border-collapse text-left font-mono text-xs tabular-nums">
        <thead>
          <tr class="border-b border-border text-muted-foreground">
            <th class="py-2 pr-3 font-sans font-medium">维度</th>
            <th class="py-2 pr-3 font-medium">样本</th>
            <th class="py-2 pr-3 font-medium">Min</th>
            <th class="py-2 pr-3 font-medium">Avg</th>
            <th class="py-2 pr-3 font-medium">P50</th>
            <th class="py-2 pr-3 font-medium">P90</th>
            <th class="py-2 pr-3 font-medium">P95</th>
            <th class="py-2 pr-3 font-medium">P99</th>
            <th class="py-2 font-medium">Max</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-border">
          <tr v-for="row in latencyRows" :key="row.label">
            <td class="py-2 pr-3 font-sans font-medium text-foreground">{{ row.label }}</td>
            <td class="py-2 pr-3">{{ row.q.count }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.min_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.avg_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.p50_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.p90_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.p95_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(row.q.p99_us) }}</td>
            <td class="py-2">{{ formatLatencyUs(row.q.max_us) }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <!-- Tenant x Product Breakdown -->
    <div v-if="callbacks.by_tenant_product.length > 0" class="overflow-x-auto">
      <div class="mb-2 text-xs font-medium text-muted-foreground">租户 × 产品对账明细</div>
      <table class="w-full border-collapse text-left font-mono text-xs tabular-nums">
        <thead>
          <tr class="border-b border-border text-muted-foreground">
            <th class="py-2 pr-3 font-sans font-medium">租户</th>
            <th class="py-2 pr-3 font-sans font-medium">产品</th>
            <th class="py-2 pr-3 font-medium">期望</th>
            <th class="py-2 pr-3 font-medium">已确认</th>
            <th class="py-2 pr-3 font-medium">到达率</th>
            <th class="py-2 pr-3 font-medium">重试率</th>
            <th class="py-2 pr-3 font-medium">验签通过</th>
            <th class="py-2 pr-3 font-medium">P50</th>
            <th class="py-2 pr-3 font-medium">P95</th>
            <th class="py-2 font-medium">P99</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-border">
          <tr
            v-for="g in callbacks.by_tenant_product"
            :key="`${g.tenant}|${g.product_id}`"
          >
            <td class="py-2 pr-3 text-foreground">{{ g.tenant }}</td>
            <td class="py-2 pr-3 text-foreground">{{ g.product_id }}</td>
            <td class="py-2 pr-3">{{ g.expected }}</td>
            <td class="py-2 pr-3">{{ g.unique_acked }}</td>
            <td
              class="py-2 pr-3"
              :class="
                (g.delivery_rate ?? 0) >= 0.999
                  ? 'text-emerald-600 dark:text-emerald-400'
                  : 'text-rose-600 dark:text-rose-400'
              "
            >
              {{ g.delivery_rate != null ? `${(g.delivery_rate * 100).toFixed(2)}%` : "-" }}
            </td>
            <td class="py-2 pr-3">
              {{ g.retry_rate != null ? `${(g.retry_rate * 100).toFixed(2)}%` : "-" }}
            </td>
            <td class="py-2 pr-3">
              {{ g.sig_valid_rate != null ? `${(g.sig_valid_rate * 100).toFixed(2)}%` : "-" }}
            </td>
            <td class="py-2 pr-3">{{ formatLatencyUs(g.p50_us) }}</td>
            <td class="py-2 pr-3">{{ formatLatencyUs(g.p95_us) }}</td>
            <td class="py-2">{{ formatLatencyUs(g.p99_us) }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <!-- Missing Events & Anomalies -->
    <div
      v-if="callbacks.reconciliation.missing_events.length > 0 || callbacks.anomalies.length > 0"
      class="grid grid-cols-1 gap-4 lg:grid-cols-2"
    >
      <div
        v-if="callbacks.reconciliation.missing_events.length > 0"
        class="overflow-x-auto rounded-lg border border-rose-500/30 bg-rose-500/5 p-3"
      >
        <div class="mb-2 text-xs font-medium text-rose-700 dark:text-rose-400">
          缺失回执 ({{ callbacks.reconciliation.missing_count }})
        </div>
        <table class="w-full border-collapse text-left font-mono text-[11px]">
          <thead>
            <tr class="border-b border-border text-muted-foreground">
              <th class="py-1.5 pr-2 font-medium">event_id</th>
              <th class="py-1.5 pr-2 font-medium">租户</th>
              <th class="py-1.5 font-medium">产品</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-border">
            <tr
              v-for="m in callbacks.reconciliation.missing_events.slice(0, 20)"
              :key="m.event_id"
            >
              <td class="py-1.5 pr-2 select-all text-foreground">{{ m.event_id }}</td>
              <td class="py-1.5 pr-2">{{ m.tenant }}</td>
              <td class="py-1.5">{{ m.product_id }}</td>
            </tr>
          </tbody>
        </table>
      </div>

      <div
        v-if="callbacks.anomalies.length > 0"
        class="overflow-x-auto rounded-lg border border-amber-500/30 bg-amber-500/5 p-3"
      >
        <div class="mb-2 text-xs font-medium text-amber-800 dark:text-amber-300">
          异常投递 ({{ callbacks.anomalies.length }})
        </div>
        <table class="w-full border-collapse text-left font-mono text-[11px]">
          <thead>
            <tr class="border-b border-border text-muted-foreground">
              <th class="py-1.5 pr-2 font-medium">类型</th>
              <th class="py-1.5 pr-2 font-medium">event_id</th>
              <th class="py-1.5 pr-2 font-medium">状态</th>
              <th class="py-1.5 font-medium">时间</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-border">
            <tr v-for="(a, idx) in callbacks.anomalies.slice(0, 20)" :key="idx">
              <td class="py-1.5 pr-2 text-foreground">{{ a.kind }}</td>
              <td class="py-1.5 pr-2">{{ a.event_id || "-" }}</td>
              <td class="py-1.5 pr-2">{{ a.sig_status || a.response_status || "-" }}</td>
              <td class="py-1.5 text-muted-foreground">{{ formatTimeMs(a.received_at_ms) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </div>
  </UiCard>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { init as initChart, use as useECharts, type EChartsType } from "echarts/core";
import { LineChart } from "echarts/charts";
import { GridComponent, LegendComponent, TooltipComponent } from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import type { RunCallbacksReport } from "../../api/types";
import { formatLatencyUs, formatTimeMs } from "../../helpers/format";
import { effectiveTheme } from "../../modules/theme";
import UiBadge from "../ui/UiBadge.vue";
import UiCard from "../ui/UiCard.vue";

useECharts([LineChart, GridComponent, LegendComponent, TooltipComponent, CanvasRenderer]);

const props = defineProps<{
  callbacks: RunCallbacksReport | null;
}>();

const chartEl = ref<HTMLDivElement | null>(null);
let chart: EChartsType | null = null;

const kpiCards = computed(() => {
  const cb = props.callbacks;
  if (!cb) return [];
  const rec = cb.reconciliation;
  const sec = cb.security;
  const lat = cb.latency;
  const rate = rec.delivery_rate;
  const invalidTotal =
    sec.sig_invalid + sec.missing_headers + sec.timestamp_expired;
  return [
    {
      label: "回调到达率",
      value: rate != null ? `${(rate * 100).toFixed(2)}%` : "-",
      sub: `确认 ${rec.unique_acked} / ${rec.expected_events}`,
      colorClass:
        rate != null && rate >= 0.999
          ? "text-emerald-600 dark:text-emerald-400"
          : "text-rose-600 dark:text-rose-400",
    },
    {
      label: "缺失回执",
      value: rec.missing_count,
      sub: `重复 ${rec.duplicate_deliveries} · 未匹配 ${rec.unmatched_events}`,
      colorClass:
        rec.missing_count === 0
          ? "text-emerald-600 dark:text-emerald-400"
          : "text-rose-600 dark:text-rose-400",
    },
    {
      label: "验签结果",
      value: `${sec.sig_valid} 有效`,
      sub: `失败 ${invalidTotal} · 结构异常 ${sec.schema_invalid}`,
      colorClass:
        invalidTotal === 0
          ? "text-emerald-600 dark:text-emerald-400"
          : "text-rose-600 dark:text-rose-400",
    },
    {
      label: "重试恢复",
      value: rec.retried_events,
      sub: `首次 ${rec.attempt_distribution.first_try} · 二次 ${rec.attempt_distribution.second_try}`,
    },
    {
      label: "投递延迟 P95",
      value: formatLatencyUs(lat.delivery_lag_us.p95_us),
      sub: `P99 ${formatLatencyUs(lat.delivery_lag_us.p99_us)}`,
    },
    {
      label: "端到端回环 P95",
      value: formatLatencyUs(lat.turnaround_us.p95_us),
      sub: `时钟偏差 P99 ${sec.clock_skew_ms.p99_skew_ms ?? "-"} ms`,
    },
  ];
});

const latencyRows = computed(() => {
  const cb = props.callbacks;
  if (!cb) return [];
  return [
    { label: "投递延迟 (Delivery Lag)", q: cb.latency.delivery_lag_us },
    { label: "端到端回环 (Turnaround)", q: cb.latency.turnaround_us },
    { label: "网络传输 (Wire Dispatch)", q: cb.latency.wire_dispatch_us },
  ];
});

function renderChart(): void {
  const cb = props.callbacks;
  if (!cb || !cb.timeseries.length || !chartEl.value) return;
  if (!chart) {
    chart = initChart(chartEl.value);
  }
  const dark = effectiveTheme.value === "black";
  const textColor = dark ? "#a1a1aa" : "#52525b";
  const splitColor = dark ? "rgba(255,255,255,0.08)" : "rgba(0,0,0,0.08)";
  const labels = cb.timeseries.map((p) => {
    const d = new Date(p.unix_sec * 1000);
    return d.toLocaleTimeString("zh-CN", { hour12: false });
  });
  chart.setOption({
    backgroundColor: "transparent",
    tooltip: { trigger: "axis" },
    legend: {
      top: 0,
      textStyle: { color: textColor, fontSize: 11 },
    },
    grid: { top: 32, left: 48, right: 56, bottom: 26 },
    xAxis: {
      type: "category",
      data: labels,
      axisLabel: { color: textColor, fontSize: 10 },
    },
    yAxis: [
      {
        type: "value",
        name: "QPS",
        axisLabel: { color: textColor, fontSize: 10 },
        nameTextStyle: { color: textColor, fontSize: 10 },
        splitLine: { lineStyle: { color: splitColor } },
      },
      {
        type: "value",
        name: "ms",
        axisLabel: { color: textColor, fontSize: 10 },
        nameTextStyle: { color: textColor, fontSize: 10 },
        splitLine: { show: false },
      },
    ],
    series: [
      {
        name: "正向 QPS",
        type: "line",
        yAxisIndex: 0,
        smooth: true,
        showSymbol: false,
        itemStyle: { color: "#3b82f6" },
        data: cb.timeseries.map((p) => p.forward_qps),
      },
      {
        name: "回调 QPS",
        type: "line",
        yAxisIndex: 0,
        smooth: true,
        showSymbol: false,
        itemStyle: { color: "#10b981" },
        data: cb.timeseries.map((p) => p.callback_qps),
      },
      {
        name: "回调 P95 (ms)",
        type: "line",
        yAxisIndex: 1,
        smooth: true,
        showSymbol: false,
        itemStyle: { color: "#f59e0b" },
        data: cb.timeseries.map((p) =>
          p.callback_p95_us != null ? Number((p.callback_p95_us / 1000).toFixed(2)) : null,
        ),
      },
    ],
  });
}

function handleResize(): void {
  chart?.resize();
}

watch(
  [() => props.callbacks, effectiveTheme],
  async () => {
    await nextTick();
    renderChart();
  },
  { deep: false },
);

onMounted(async () => {
  await nextTick();
  renderChart();
  window.addEventListener("resize", handleResize);
});

onBeforeUnmount(() => {
  window.removeEventListener("resize", handleResize);
  chart?.dispose();
  chart = null;
});
</script>
