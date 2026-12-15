<template>
  <div class="grid grid-cols-1 gap-3 lg:grid-cols-2">
    <UiCard class="space-y-1.5 p-3.5">
      <div class="flex items-center justify-between gap-2">
        <h2 class="text-xs font-semibold text-foreground">每秒吞吐与错误趋势</h2>
        <span class="font-mono text-[11px] text-muted-foreground">
          {{ hasWarmup ? "阴影为预热期 · req/s" : "req/s" }}
        </span>
      </div>
      <div class="relative h-56 w-full">
        <div ref="throughputEl" class="h-full w-full" />
        <div
          v-if="series.length === 0"
          class="pointer-events-none absolute inset-0 flex items-center justify-center text-xs text-muted-foreground"
        >
          暂无秒级吞吐数据
        </div>
      </div>
    </UiCard>

    <UiCard class="space-y-1.5 p-3.5">
      <div class="flex items-center justify-between gap-2">
        <h2 class="text-xs font-semibold text-foreground">响应延迟分位趋势</h2>
        <span class="font-mono text-[11px] text-muted-foreground">ms</span>
      </div>
      <div class="relative h-56 w-full">
        <div ref="latencyEl" class="h-full w-full" />
        <div
          v-if="!hasLatencySeries"
          class="pointer-events-none absolute inset-0 flex items-center justify-center text-xs text-muted-foreground"
        >
          暂无秒级延迟数据
        </div>
      </div>
    </UiCard>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import {
  init as initChart,
  use as useECharts,
  type EChartsType,
} from "echarts/core";
import { LineChart } from "echarts/charts";
import {
  GridComponent,
  LegendComponent,
  MarkAreaComponent,
  MarkLineComponent,
  TooltipComponent,
} from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import type { TimePoint, TimelineEvent } from "../../api/types";
import { effectiveTheme } from "../../modules/theme";
import UiCard from "../ui/UiCard.vue";

useECharts([
  LineChart,
  GridComponent,
  LegendComponent,
  MarkAreaComponent,
  MarkLineComponent,
  TooltipComponent,
  CanvasRenderer,
]);

const props = defineProps<{
  series: TimePoint[];
  timeline: TimelineEvent[];
}>();

const throughputEl = ref<HTMLDivElement | null>(null);
const latencyEl = ref<HTMLDivElement | null>(null);
let throughputChart: EChartsType | null = null;
let latencyChart: EChartsType | null = null;

const hasWarmup = computed(() => props.series.some((p) => p.warmup));
const hasLatencySeries = computed(() =>
  props.series.some(
    (p) =>
      p.p50_us != null ||
      p.p95_us != null ||
      p.p99_us != null ||
      p.avg_latency_us != null,
  ),
);

function pad2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

function formatSec(p: TimePoint): string {
  const raw = p.unix_sec ?? p.started_at;
  if (!raw) return "";
  const ms = raw > 1e11 ? raw : raw * 1000;
  const d = new Date(ms);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

function toMs(us: number | null | undefined): number | null {
  if (us === null || us === undefined) return null;
  return Number((us / 1000).toFixed(2));
}

function renderCharts(): void {
  const pts = props.series;
  const dark = effectiveTheme.value === "black";
  const textColor = dark ? "#949ca9" : "#475569";
  const splitColor = dark ? "rgba(255,255,255,0.06)" : "rgba(15,23,42,0.06)";
  const labels = pts.map(formatSec);
  const showSym = pts.length <= 2;
  const smoothLine = pts.length <= 300;
  const animate = pts.length <= 300;

  const secToIdx = new Map<number, number>();
  const warmupAreas: [{ xAxis: string }, { xAxis: string }][] = [];
  let wStart: number | null = null;
  pts.forEach((p, idx) => {
    if (p.unix_sec != null && !secToIdx.has(p.unix_sec)) {
      secToIdx.set(p.unix_sec, idx);
    }
    if (p.warmup && wStart === null) wStart = idx;
    if ((!p.warmup || idx === pts.length - 1) && wStart !== null) {
      const endIdx = p.warmup ? idx : idx - 1;
      warmupAreas.push([{ xAxis: labels[wStart] }, { xAxis: labels[endIdx] }]);
      wStart = null;
    }
  });

  const eventLines: { xAxis: string; name: string }[] = [];
  const labelMap: Record<string, string> = {
    traffic: "调参",
    paused: "暂停",
    resumed: "恢复",
    guard_paused: "熔断暂停",
    guard_stopped: "熔断停止",
    resume: "续跑",
    interrupted: "中断",
    stop: "停止",
  };
  for (const ev of props.timeline) {
    if (!(ev.event in labelMap)) continue;
    const sec = Math.floor(ev.ts / 1000);
    const idx = secToIdx.get(sec);
    if (idx !== undefined) {
      eventLines.push({ xAxis: labels[idx], name: labelMap[ev.event] });
    }
  }

  if (throughputEl.value && pts.length > 0) {
    if (!throughputChart) throughputChart = initChart(throughputEl.value);
    throughputChart.setOption(
      {
        animation: animate,
        backgroundColor: "transparent",
        tooltip: { trigger: "axis" },
        legend: {
          top: 0,
          itemWidth: 12,
          itemHeight: 8,
          textStyle: { color: textColor, fontSize: 11 },
        },
        grid: { top: 28, left: 42, right: 14, bottom: 22 },
        xAxis: {
          type: "category",
          data: labels,
          axisLabel: { color: textColor, fontSize: 10 },
        },
        yAxis: {
          type: "value",
          axisLabel: { color: textColor, fontSize: 10 },
          splitLine: { lineStyle: { color: splitColor, type: "dashed" } },
        },
        series: [
          {
            name: "总请求/s",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 2 },
            itemStyle: { color: "#3b82f6" },
            data: pts.map((p) => p.samples || 0),
            markArea: warmupAreas.length
              ? { itemStyle: { color: "rgba(245,158,11,0.12)" }, data: warmupAreas }
              : undefined,
            markLine: eventLines.length
              ? {
                  symbol: "none",
                  lineStyle: { color: "#f59e0b", type: "dotted" },
                  data: eventLines,
                }
              : undefined,
          },
          {
            name: "成功/s",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 1.5 },
            itemStyle: { color: "#10b981" },
            data: pts.map((p) => p.success || 0),
          },
          {
            name: "失败/s",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 1.5 },
            itemStyle: { color: "#f43f5e" },
            data: pts.map((p) => p.failure || 0),
          },
          ...(pts.some((p) => p.target_qps != null)
            ? [
                {
                  name: "目标 QPS",
                  type: "line" as const,
                  showSymbol: false,
                  smooth: false,
                  lineStyle: { width: 1.5, type: "dashed" as const },
                  itemStyle: { color: "#f59e0b" },
                  data: pts.map((p) => p.target_qps ?? null),
                },
              ]
            : []),
        ],
      },
      true,
    );
  }

  if (latencyEl.value && hasLatencySeries.value) {
    if (!latencyChart) latencyChart = initChart(latencyEl.value);
    latencyChart.setOption(
      {
        animation: animate,
        backgroundColor: "transparent",
        tooltip: { trigger: "axis" },
        legend: {
          top: 0,
          itemWidth: 12,
          itemHeight: 8,
          textStyle: { color: textColor, fontSize: 11 },
        },
        grid: { top: 28, left: 46, right: 14, bottom: 22 },
        xAxis: {
          type: "category",
          data: labels,
          axisLabel: { color: textColor, fontSize: 10 },
        },
        yAxis: {
          type: "value",
          axisLabel: { color: textColor, fontSize: 10 },
          splitLine: { lineStyle: { color: splitColor, type: "dashed" } },
        },
        series: [
          {
            name: "Avg",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 1.5, type: "dashed" },
            itemStyle: { color: "#64748b" },
            data: pts.map((p) => toMs(p.avg_latency_us)),
          },
          {
            name: "P50",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 1.5 },
            itemStyle: { color: "#10b981" },
            data: pts.map((p) => toMs(p.p50_us)),
          },
          {
            name: "P95",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 2 },
            itemStyle: { color: "#f59e0b" },
            data: pts.map((p) => toMs(p.p95_us)),
          },
          {
            name: "P99",
            type: "line",
            showSymbol: showSym,
            smooth: smoothLine,
            lineStyle: { width: 2 },
            itemStyle: { color: "#f43f5e" },
            data: pts.map((p) => toMs(p.p99_us)),
          },
        ],
      },
      true,
    );
  }
}

function handleResize(): void {
  throughputChart?.resize();
  latencyChart?.resize();
}

watch(
  [() => props.series, () => props.timeline, effectiveTheme],
  async () => {
    await nextTick();
    renderCharts();
  },
  { deep: false },
);

onMounted(async () => {
  await nextTick();
  renderCharts();
  window.addEventListener("resize", handleResize);
});

onBeforeUnmount(() => {
  window.removeEventListener("resize", handleResize);
  throughputChart?.dispose();
  latencyChart?.dispose();
  throughputChart = null;
  latencyChart = null;
});
</script>
