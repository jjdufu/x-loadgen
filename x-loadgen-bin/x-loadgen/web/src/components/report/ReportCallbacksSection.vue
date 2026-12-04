<template>
  <UiCard v-if="callbacks" class="overflow-hidden">
    <!-- Mazbri-style borderless card header -->
    <div class="flex flex-wrap items-center justify-between gap-2 px-4 pt-3.5 pb-2">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-[13px] font-semibold text-foreground">异步回调汇总</h2>
        <UiBadge
          v-for="ep in callbacks.endpoints"
          :key="ep.id"
          variant="muted"
          class="font-mono text-[10px]"
        >
          {{ ep.slug }} ({{ ep.protocol }})
        </UiBadge>
      </div>
      <div class="flex flex-wrap items-center gap-3 font-mono text-[11px] text-muted-foreground tabular-nums">
        <span>
          送达
          <strong :class="deliveryRateOk ? 'text-[var(--status-ok-fg)]' : 'text-[var(--status-err-fg)]'">
            {{ callbacks.reconciliation.unique_acked }}/{{ callbacks.reconciliation.expected_events }}
            ({{ deliveryRateText }})
          </strong>
        </span>
        <span>
          验签失败
          <strong :class="invalidSigTotal === 0 ? 'text-[var(--status-ok-fg)]' : 'text-[var(--status-err-fg)]'">
            {{ invalidSigTotal }}
          </strong>
        </span>
        <span>投递 P95/P99 <strong class="text-foreground">{{ formatLatencyUs(callbacks.latency.delivery_lag_us.p95_us) }} / {{ formatLatencyUs(callbacks.latency.delivery_lag_us.p99_us) }}</strong></span>
        <span>冷却 {{ callbacks.drain.elapsed_ms ?? 0 }}ms</span>
        <UiBadge :variant="callbacks.drain.timed_out ? 'warning' : 'success'">
          {{ callbacks.drain.timed_out ? "冷却超时" : "冷却完成" }}
        </UiBadge>
      </div>
    </div>

    <div class="space-y-3 px-4 pt-1 pb-4">
      <!-- Chart + Latency Quantiles Side-by-Side (borderless soft matte wells) -->
      <div class="grid grid-cols-1 gap-3 lg:grid-cols-12">
        <div
          v-if="callbacks.timeseries.length > 0"
          class="rounded-lg bg-muted/45 p-3 lg:col-span-7"
        >
          <div class="mb-1 text-[11px] font-medium text-muted-foreground">
            正向请求 vs 回调到达与 P95 延迟
          </div>
          <div ref="chartEl" class="h-48 w-full" />
        </div>

        <div
          class="overflow-x-auto rounded-lg bg-muted/45 p-3"
          :class="callbacks.timeseries.length > 0 ? 'lg:col-span-5' : 'lg:col-span-12'"
        >
          <div class="mb-1.5 text-[11px] font-medium text-muted-foreground">回调耗时分位</div>
          <table class="w-full border-collapse text-right font-mono text-[11px] tabular-nums">
            <thead>
              <tr class="text-muted-foreground">
                <th class="py-1.5 pr-2 text-left font-sans font-medium">维度</th>
                <th class="px-1.5 py-1.5 font-medium">Avg</th>
                <th class="px-1.5 py-1.5 font-medium">P50</th>
                <th class="px-1.5 py-1.5 font-medium">P95</th>
                <th class="px-1.5 py-1.5 font-medium">P99</th>
                <th class="py-1.5 pl-1.5 font-medium">Max</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border/40">
              <tr v-for="row in latencyRows" :key="row.label">
                <td class="py-1.5 pr-2 text-left font-sans font-medium text-foreground">{{ row.label }}</td>
                <td class="px-1.5 py-1.5">{{ formatLatencyUs(row.q.avg_us) }}</td>
                <td class="px-1.5 py-1.5">{{ formatLatencyUs(row.q.p50_us) }}</td>
                <td class="px-1.5 py-1.5">{{ formatLatencyUs(row.q.p95_us) }}</td>
                <td class="px-1.5 py-1.5 font-semibold text-foreground">{{ formatLatencyUs(row.q.p99_us) }}</td>
                <td class="py-1.5 pl-1.5">{{ formatLatencyUs(row.q.max_us) }}</td>
              </tr>
            </tbody>
          </table>
          <div class="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 border-t border-border/40 pt-2 font-mono text-[11px] text-muted-foreground tabular-nums">
            <span>首次送达 {{ callbacks.reconciliation.attempt_distribution.first_try }}</span>
            <span>重试恢复 {{ callbacks.reconciliation.retried_events }}</span>
            <span>缺失 {{ callbacks.reconciliation.missing_count }}</span>
            <span>重复 {{ callbacks.reconciliation.duplicate_deliveries }}</span>
            <span>时钟偏差 P99 {{ callbacks.security.clock_skew_ms.p99_skew_ms ?? "-" }}ms</span>
          </div>
        </div>
      </div>

      <!-- Compact Tenant x Product Reconciliation Table (Mazbri rounded thead, whisper dividers) -->
      <div v-if="callbacks.by_tenant_product.length > 0" class="overflow-x-auto">
        <table class="w-full border-collapse text-right font-mono text-xs tabular-nums">
          <thead>
            <tr class="bg-[var(--table-thead-bg)] text-[11px] text-muted-foreground">
              <th class="rounded-l-lg px-3 py-2 text-left font-sans font-medium">租户</th>
              <th class="px-2 py-2 text-left font-sans font-medium">产品</th>
              <th class="px-2 py-2 font-medium">期望</th>
              <th class="px-2 py-2 font-medium">送达</th>
              <th class="px-2 py-2 font-medium">到达率</th>
              <th class="px-2 py-2 font-medium">重试</th>
              <th class="px-2 py-2 font-medium">验签通过</th>
              <th class="px-2 py-2 font-medium">P50</th>
              <th class="px-2 py-2 font-medium">P95</th>
              <th class="rounded-r-lg px-3 py-2 font-medium">P99</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-border/40">
            <tr
              v-for="g in callbacks.by_tenant_product"
              :key="`${g.tenant}|${g.product_id}`"
              class="transition-colors hover:bg-[var(--row-hover)]"
            >
              <td class="px-3 py-1.5 text-left text-foreground">{{ g.tenant }}</td>
              <td class="px-2 py-1.5 text-left text-muted-foreground">{{ g.product_id }}</td>
              <td class="px-2 py-1.5">{{ g.expected }}</td>
              <td class="px-2 py-1.5">{{ g.unique_acked }}</td>
              <td
                class="px-2 py-1.5 font-semibold"
                :class="
                  (g.delivery_rate ?? 0) >= 0.999
                    ? 'text-[var(--status-ok-fg)]'
                    : 'text-[var(--status-err-fg)]'
                "
              >
                {{ g.delivery_rate != null ? `${(g.delivery_rate * 100).toFixed(2)}%` : "-" }}
              </td>
              <td class="px-2 py-1.5">{{ g.retried }}</td>
              <td class="px-2 py-1.5">
                {{ g.sig_valid_rate != null ? `${(g.sig_valid_rate * 100).toFixed(2)}%` : "-" }}
              </td>
              <td class="px-2 py-1.5">{{ formatLatencyUs(g.p50_us) }}</td>
              <td class="px-2 py-1.5">{{ formatLatencyUs(g.p95_us) }}</td>
              <td class="px-3 py-1.5 font-medium text-foreground">{{ formatLatencyUs(g.p99_us) }}</td>
            </tr>
          </tbody>
          <tfoot>
            <tr class="bg-muted/55 font-semibold text-foreground">
              <td class="rounded-l-lg px-3 py-2 text-left font-sans" colspan="2">合计 (TOTAL)</td>
              <td class="px-2 py-2">{{ callbacks.reconciliation.expected_events }}</td>
              <td class="px-2 py-2">{{ callbacks.reconciliation.unique_acked }}</td>
              <td
                class="px-2 py-2"
                :class="deliveryRateOk ? 'text-emerald-600 dark:text-emerald-400' : 'text-rose-600 dark:text-rose-400'"
              >
                {{ deliveryRateText }}
              </td>
              <td class="px-2 py-2">{{ callbacks.reconciliation.retried_events }}</td>
              <td class="px-2 py-2">{{ callbacks.security.sig_valid }} / {{ callbacks.reconciliation.total_deliveries }}</td>
              <td class="px-2 py-2">{{ formatLatencyUs(callbacks.latency.delivery_lag_us.p50_us) }}</td>
              <td class="px-2 py-2">{{ formatLatencyUs(callbacks.latency.delivery_lag_us.p95_us) }}</td>
              <td class="px-3 py-2">{{ formatLatencyUs(callbacks.latency.delivery_lag_us.p99_us) }}</td>
            </tr>
          </tfoot>
        </table>
      </div>

      <!-- Missing Events & Anomalies (only when non-empty) -->
      <div
        v-if="callbacks.reconciliation.missing_events.length > 0 || callbacks.anomalies.length > 0"
        class="grid grid-cols-1 gap-3 lg:grid-cols-2"
      >
        <div
          v-if="callbacks.reconciliation.missing_events.length > 0"
          class="overflow-x-auto rounded-md border border-rose-500/30 bg-rose-500/5 p-3"
        >
          <div class="mb-1.5 text-xs font-medium text-rose-700 dark:text-rose-400">
            缺失回执 ({{ callbacks.reconciliation.missing_count }})
          </div>
          <table class="w-full border-collapse text-left font-mono text-[11px]">
            <thead>
              <tr class="border-b border-border text-muted-foreground">
                <th class="py-1 pr-2 font-medium">event_id</th>
                <th class="py-1 pr-2 font-medium">租户</th>
                <th class="py-1 font-medium">产品</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border/60">
              <tr
                v-for="m in callbacks.reconciliation.missing_events.slice(0, 20)"
                :key="m.event_id"
              >
                <td class="py-1 pr-2 select-all text-foreground">{{ m.event_id }}</td>
                <td class="py-1 pr-2">{{ m.tenant }}</td>
                <td class="py-1">{{ m.product_id }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <div
          v-if="callbacks.anomalies.length > 0"
          class="overflow-x-auto rounded-md border border-amber-500/30 bg-amber-500/5 p-3"
        >
          <div class="mb-1.5 text-xs font-medium text-amber-800 dark:text-amber-300">
            异常投递 ({{ callbacks.anomalies.length }})
          </div>
          <table class="w-full border-collapse text-left font-mono text-[11px]">
            <thead>
              <tr class="border-b border-border text-muted-foreground">
                <th class="py-1 pr-2 font-medium">类型</th>
                <th class="py-1 pr-2 font-medium">event_id</th>
                <th class="py-1 pr-2 font-medium">状态</th>
                <th class="py-1 font-medium">时间</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border/60">
              <tr v-for="(a, idx) in callbacks.anomalies.slice(0, 20)" :key="idx">
                <td class="py-1 pr-2 text-foreground">{{ a.kind }}</td>
                <td class="py-1 pr-2">{{ a.event_id || "-" }}</td>
                <td class="py-1 pr-2">{{ a.sig_status || a.response_status || "-" }}</td>
                <td class="py-1 text-muted-foreground">{{ formatTimeMs(a.received_at_ms) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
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

const deliveryRateOk = computed(
  () => (props.callbacks?.reconciliation.delivery_rate ?? 0) >= 0.999,
);

const deliveryRateText = computed(() => {
  const rate = props.callbacks?.reconciliation.delivery_rate;
  return rate != null ? `${(rate * 100).toFixed(2)}%` : "-";
});

const invalidSigTotal = computed(() => {
  const sec = props.callbacks?.security;
  if (!sec) return 0;
  return sec.sig_invalid + sec.missing_headers + sec.timestamp_expired;
});

const latencyRows = computed(() => {
  const cb = props.callbacks;
  if (!cb) return [];
  return [
    { label: "投递延迟", q: cb.latency.delivery_lag_us },
    { label: "端到端回环", q: cb.latency.turnaround_us },
    { label: "网络传输", q: cb.latency.wire_dispatch_us },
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
      itemWidth: 12,
      itemHeight: 8,
      textStyle: { color: textColor, fontSize: 11 },
    },
    grid: { top: 26, left: 40, right: 48, bottom: 22 },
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
        splitLine: { lineStyle: { color: splitColor, type: "dashed" } },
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
