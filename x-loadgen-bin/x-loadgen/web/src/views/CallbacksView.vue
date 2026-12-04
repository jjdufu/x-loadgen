<template>
  <div class="min-h-0 w-full flex-1 overflow-y-auto bg-background">
    <div class="mx-auto max-w-7xl space-y-5 p-4 sm:p-6 lg:p-8">
      <!-- Top Toolbar -->
      <div class="flex flex-wrap items-center justify-between gap-3">
        <UiSearchInput
          v-model="searchQuery"
          placeholder="insure-core-cb"
          aria-label="搜索回调端点"
          wrapper-class="min-w-0 flex-1 sm:w-72 sm:flex-none"
        />
        <div class="flex items-center gap-2">
          <UiButton variant="outline" size="sm" :disabled="loading" @click="refreshEndpoints">
            <RefreshCw class="h-3.5 w-3.5" :class="loading ? 'animate-spin' : ''" />
            <span>刷新</span>
          </UiButton>
          <UiButton variant="default" size="sm" @click="openEditor(null)">
            <Plus class="h-3.5 w-3.5" />
            <span>新建端点</span>
          </UiButton>
        </div>
      </div>

      <!-- Empty State -->
      <UiCard
        v-if="filteredEndpoints.length === 0 && !loading"
        class="flex flex-col items-center justify-center gap-3 border-dashed py-16 text-center"
      >
        <div class="flex h-11 w-11 items-center justify-center rounded-xl border border-border bg-muted/50 text-muted-foreground">
          <Webhook class="h-5 w-5" />
        </div>
        <p class="text-sm font-medium text-foreground">
          {{ searchQuery.trim() ? "无匹配端点" : "暂无回调端点" }}
        </p>
        <UiButton v-if="!searchQuery.trim()" variant="outline" size="sm" @click="openEditor(null)">
          <Plus class="h-3.5 w-3.5" />
          <span>新建端点</span>
        </UiButton>
      </UiCard>

      <!-- Main Split Layout -->
      <div v-else class="grid grid-cols-1 gap-5 lg:grid-cols-12">
        <!-- Endpoint List -->
        <div class="space-y-3 lg:col-span-4">
          <UiCard
            v-for="ep in filteredEndpoints"
            :key="ep.id"
            class="cursor-pointer space-y-3 p-4 transition-colors"
            :class="
              selectedId === ep.id
                ? 'border-foreground/50 bg-accent/30'
                : 'hover:border-border-hover hover:bg-accent-soft-hover'
            "
            @click="selectEndpoint(ep.id)"
          >
            <div class="flex items-start justify-between gap-2">
              <div class="min-w-0">
                <div class="truncate text-sm font-semibold text-foreground">{{ ep.name }}</div>
                <div class="truncate font-mono text-xs text-muted-foreground">{{ ep.slug }}</div>
              </div>
              <div class="flex shrink-0 items-center gap-1.5">
                <UiBadge :variant="ep.enabled ? 'success' : 'muted'">
                  {{ ep.enabled ? "已启用" : "已停用" }}
                </UiBadge>
                <UiBadge variant="outline" class="font-mono text-[10px]">
                  {{ ep.protocol }}
                </UiBadge>
              </div>
            </div>

            <div class="grid grid-cols-2 gap-2 rounded-md border border-border bg-surface/50 p-2.5 font-mono text-[11px] tabular-nums">
              <div class="text-muted-foreground">
                接收 <strong class="text-foreground">{{ ep.total_deliveries }}</strong>
              </div>
              <div class="text-muted-foreground">
                确认 <strong class="text-emerald-600 dark:text-emerald-400">{{ ep.acked_deliveries }}</strong>
              </div>
              <div class="text-muted-foreground">
                验签失败 <strong :class="ep.invalid_sig_deliveries > 0 ? 'text-rose-600 dark:text-rose-400' : 'text-foreground'">{{ ep.invalid_sig_deliveries }}</strong>
              </div>
              <div class="truncate text-muted-foreground">
                策略 <strong class="text-foreground">{{ formatFaultMode(ep.fault_policy.mode) }}</strong>
              </div>
            </div>

            <div class="flex items-center justify-between gap-1 pt-0.5" @click.stop>
              <span class="truncate font-mono text-[11px] text-muted-foreground">
                {{ formatAckPreset(ep.ack_preset) }}
              </span>
              <div class="flex items-center gap-1">
                <UiButton
                  variant="ghost"
                  size="icon-sm"
                  title="复制地址"
                  aria-label="复制接收地址"
                  @click="copyIngestUrl(ep)"
                >
                  <Copy class="h-3.5 w-3.5" />
                </UiButton>
                <UiButton
                  variant="ghost"
                  size="icon-sm"
                  title="编辑"
                  aria-label="编辑端点"
                  @click="openEditor(ep)"
                >
                  <Edit3 class="h-3.5 w-3.5" />
                </UiButton>
                <UiButton
                  variant="ghost"
                  size="icon-sm"
                  title="删除"
                  aria-label="删除端点"
                  class="hover:text-rose-600 dark:hover:text-rose-400"
                  @click="removeEndpoint(ep)"
                >
                  <Trash2 class="h-3.5 w-3.5" />
                </UiButton>
              </div>
            </div>
          </UiCard>
        </div>

        <!-- Selected Endpoint Inspector -->
        <div class="space-y-4 lg:col-span-8">
          <UiCard v-if="!selectedEndpoint" class="p-12 text-center text-sm text-muted-foreground">
            未选中端点
          </UiCard>

          <template v-else>
            <!-- Endpoint URL & Quick Info -->
            <UiCard class="space-y-3 p-4">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="text-sm font-semibold text-foreground">{{ selectedEndpoint.name }}</div>
                  <div class="mt-0.5 break-all font-mono text-xs text-muted-foreground">
                    {{ fullIngestUrl(selectedEndpoint) }}
                  </div>
                </div>
                <div class="flex items-center gap-2">
                  <UiButton variant="outline" size="sm" @click="copyIngestUrl(selectedEndpoint)">
                    <Copy class="h-3.5 w-3.5" />
                    <span>复制地址</span>
                  </UiButton>
                  <UiButton variant="outline" size="sm" @click="openEditor(selectedEndpoint)">
                    <Edit3 class="h-3.5 w-3.5" />
                    <span>编辑</span>
                  </UiButton>
                </div>
              </div>
              <div class="flex flex-wrap gap-x-4 gap-y-1 font-mono text-[11px] text-muted-foreground tabular-nums">
                <span>密钥 {{ selectedEndpoint.secret_key_masked || "-" }}</span>
                <span>延迟 {{ selectedEndpoint.latency_min_ms }}–{{ selectedEndpoint.latency_max_ms }} ms</span>
                <span>偏差上限 {{ selectedEndpoint.max_skew_secs }}s</span>
                <span>保留 {{ selectedEndpoint.max_retain_rows }} 条</span>
              </div>
            </UiCard>

            <!-- Deliveries / Report Tabs -->
            <UiCard class="overflow-hidden">
              <div class="flex h-11 items-center justify-between border-b border-border bg-surface/50 px-4">
                <div class="flex h-full items-center gap-1" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    :aria-selected="activeTab === 'deliveries'"
                    class="relative inline-flex h-full cursor-pointer items-center gap-1.5 px-3 text-xs font-medium"
                    :class="activeTab === 'deliveries' ? 'text-foreground' : 'text-muted-foreground hover:text-foreground'"
                    @click="activeTab = 'deliveries'"
                  >
                    <span>投递记录</span>
                    <span class="rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] tabular-nums">
                      {{ deliveriesTotal }}
                    </span>
                    <span
                      v-if="activeTab === 'deliveries'"
                      class="absolute inset-x-2 bottom-0 h-[2px] rounded-full bg-foreground"
                    />
                  </button>
                  <button
                    type="button"
                    role="tab"
                    :aria-selected="activeTab === 'report'"
                    class="relative inline-flex h-full cursor-pointer items-center gap-1.5 px-3 text-xs font-medium"
                    :class="activeTab === 'report' ? 'text-foreground' : 'text-muted-foreground hover:text-foreground'"
                    @click="switchToReport"
                  >
                    <span>端点报告</span>
                    <span
                      v-if="activeTab === 'report'"
                      class="absolute inset-x-2 bottom-0 h-[2px] rounded-full bg-foreground"
                    />
                  </button>
                </div>

                <div class="flex items-center gap-2">
                  <UiButton
                    v-if="activeTab === 'deliveries'"
                    variant="ghost"
                    size="xs"
                    class="text-rose-600 dark:text-rose-400"
                    :disabled="deliveriesTotal === 0"
                    @click="clearDeliveries"
                  >
                    清空记录
                  </UiButton>
                  <UiButton variant="outline" size="xs" @click="refreshActiveTab">
                    刷新
                  </UiButton>
                </div>
              </div>

              <!-- Tab 1: Deliveries Table -->
              <div v-if="activeTab === 'deliveries'" class="space-y-4 p-4">
                <div class="flex flex-wrap items-end gap-2.5">
                  <div class="space-y-1">
                    <label class="block text-[11px] font-medium text-muted-foreground">event_id</label>
                    <UiInput v-model="filterEventId" size="sm" mono placeholder="evt-001" class="w-44" />
                  </div>
                  <div class="space-y-1">
                    <label class="block text-[11px] font-medium text-muted-foreground">验签状态</label>
                    <UiSelect v-model="filterSigStatus" size="sm" wrapper-class="w-36" aria-label="验签状态">
                      <option value="">全部</option>
                      <option value="valid">valid</option>
                      <option value="invalid_mac">invalid_mac</option>
                      <option value="missing_headers">missing_headers</option>
                      <option value="timestamp_expired">timestamp_expired</option>
                    </UiSelect>
                  </div>
                  <div class="space-y-1">
                    <label class="block text-[11px] font-medium text-muted-foreground">产品</label>
                    <UiInput v-model="filterProductId" size="sm" mono placeholder="30000101" class="w-32" />
                  </div>
                  <div class="space-y-1">
                    <label class="block text-[11px] font-medium text-muted-foreground">租户</label>
                    <UiInput v-model="filterTenantId" size="sm" mono placeholder="tenant-a" class="w-32" />
                  </div>
                  <UiButton variant="outline" size="sm" :disabled="deliveriesLoading" @click="loadDeliveries(0)">
                    检索
                  </UiButton>
                </div>

                <div v-if="deliveries.length === 0" class="py-10 text-center text-xs text-muted-foreground">
                  暂无投递记录
                </div>

                <div v-else class="overflow-x-auto">
                  <table class="w-full border-collapse whitespace-nowrap text-left font-mono text-xs tabular-nums">
                    <thead>
                      <tr class="border-b border-border text-muted-foreground">
                        <th class="py-2 pr-3 font-medium">时间</th>
                        <th class="py-2 pr-3 font-medium">event_id</th>
                        <th class="py-2 pr-3 font-medium">次序</th>
                        <th class="py-2 pr-3 font-medium">验签</th>
                        <th class="py-2 pr-3 font-medium">响应</th>
                        <th class="py-2 pr-3 font-medium">产品</th>
                        <th class="py-2 pr-3 font-medium">偏差</th>
                        <th class="py-2 font-medium">回执号</th>
                      </tr>
                    </thead>
                    <tbody class="divide-y divide-border">
                      <tr
                        v-for="row in deliveries"
                        :key="row.id"
                        class="cursor-pointer transition-colors hover:bg-accent-soft-hover"
                        @click="openDeliveryDetail(row.id)"
                      >
                        <td class="py-2 pr-3 text-muted-foreground">{{ formatTimeMs(row.received_at_ms) }}</td>
                        <td class="max-w-[180px] truncate py-2 pr-3 text-foreground">{{ row.event_id || "-" }}</td>
                        <td class="py-2 pr-3">#{{ row.attempt_seq }}</td>
                        <td class="py-2 pr-3">
                          <UiBadge :variant="row.sig_status === 'valid' ? 'success' : 'destructive'">
                            {{ row.sig_status }}
                          </UiBadge>
                        </td>
                        <td
                          class="py-2 pr-3 font-semibold"
                          :class="
                            row.response_status >= 200 && row.response_status < 300
                              ? 'text-emerald-600 dark:text-emerald-400'
                              : 'text-rose-600 dark:text-rose-400'
                          "
                        >
                          {{ row.response_status }}
                        </td>
                        <td class="py-2 pr-3 text-muted-foreground">{{ row.product_id || "-" }}</td>
                        <td class="py-2 pr-3 text-muted-foreground">
                          {{ row.skew_ms != null ? `${row.skew_ms}ms` : "-" }}
                        </td>
                        <td class="py-2 text-muted-foreground">{{ row.receipt_no || "-" }}</td>
                      </tr>
                    </tbody>
                  </table>
                </div>

                <div v-if="deliveriesTotal > PAGE_SIZE" class="flex items-center justify-between pt-1 text-xs text-muted-foreground">
                  <span>第 {{ Math.floor(deliveriesOffset / PAGE_SIZE) + 1 }} 页 · 共 {{ deliveriesTotal }} 条</span>
                  <div class="flex items-center gap-2">
                    <UiButton
                      variant="outline"
                      size="xs"
                      :disabled="deliveriesOffset === 0"
                      @click="loadDeliveries(Math.max(0, deliveriesOffset - PAGE_SIZE))"
                    >
                      上一页
                    </UiButton>
                    <UiButton
                      variant="outline"
                      size="xs"
                      :disabled="deliveriesOffset + PAGE_SIZE >= deliveriesTotal"
                      @click="loadDeliveries(deliveriesOffset + PAGE_SIZE)"
                    >
                      下一页
                    </UiButton>
                  </div>
                </div>
              </div>

              <!-- Tab 2: Endpoint Report -->
              <div v-else class="space-y-4 p-4">
                <div v-if="!endpointReport" class="py-10 text-center text-xs text-muted-foreground">
                  加载中…
                </div>
                <template v-else>
                  <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
                    <div class="rounded-lg border border-border bg-surface/50 p-3">
                      <div class="text-xs text-muted-foreground">总投递</div>
                      <div class="mt-1 font-mono text-base font-semibold tabular-nums">
                        {{ endpointReport.summary.total_deliveries }}
                      </div>
                    </div>
                    <div class="rounded-lg border border-border bg-surface/50 p-3">
                      <div class="text-xs text-muted-foreground">已确认事件</div>
                      <div class="mt-1 font-mono text-base font-semibold text-emerald-600 dark:text-emerald-400 tabular-nums">
                        {{ endpointReport.summary.acked_events }} / {{ endpointReport.summary.unique_events }}
                      </div>
                    </div>
                    <div class="rounded-lg border border-border bg-surface/50 p-3">
                      <div class="text-xs text-muted-foreground">验签通过 / 失败</div>
                      <div class="mt-1 font-mono text-base font-semibold tabular-nums">
                        {{ endpointReport.security.sig_valid }} /
                        {{
                          endpointReport.security.sig_invalid +
                            endpointReport.security.missing_headers +
                            endpointReport.security.timestamp_expired
                        }}
                      </div>
                    </div>
                    <div class="rounded-lg border border-border bg-surface/50 p-3">
                      <div class="text-xs text-muted-foreground">传输延迟 P95</div>
                      <div class="mt-1 font-mono text-base font-semibold tabular-nums">
                        {{ formatLatencyUs(endpointReport.latency.wire_dispatch_us.p95_us) }}
                      </div>
                    </div>
                  </div>

                  <div class="flex flex-wrap gap-2 font-mono text-xs">
                    <span
                      v-for="[st, cnt] in Object.entries(endpointReport.summary.response_statuses)"
                      :key="st"
                      class="rounded border border-border px-2 py-1"
                    >
                      HTTP {{ st }} × {{ cnt }}
                    </span>
                  </div>

                  <div v-if="endpointReport.by_product.length > 0" class="overflow-x-auto">
                    <table class="w-full border-collapse text-left font-mono text-xs tabular-nums">
                      <thead>
                        <tr class="border-b border-border text-muted-foreground">
                          <th class="py-2 pr-3 font-sans font-medium">产品</th>
                          <th class="py-2 pr-3 font-medium">投递次数</th>
                          <th class="py-2 pr-3 font-medium">已确认</th>
                          <th class="py-2 font-medium">验签有效</th>
                        </tr>
                      </thead>
                      <tbody class="divide-y divide-border">
                        <tr v-for="p in endpointReport.by_product" :key="p.product_id">
                          <td class="py-2 pr-3 text-foreground">{{ p.product_id }}</td>
                          <td class="py-2 pr-3">{{ p.deliveries }}</td>
                          <td class="py-2 pr-3 text-emerald-600 dark:text-emerald-400">{{ p.acked }}</td>
                          <td class="py-2">{{ p.sig_valid }}</td>
                        </tr>
                      </tbody>
                    </table>
                  </div>
                </template>
              </div>
            </UiCard>
          </template>
        </div>
      </div>
    </div>

    <!-- Create / Edit Endpoint Dialog -->
    <UiDialog
      :open="editorOpen"
      :title="editingId ? '编辑端点' : '新建端点'"
      max-width="3xl"
      @close="editorOpen = false"
    >
      <div class="space-y-4">
        <div class="grid grid-cols-1 gap-4 md:grid-cols-2">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">端点标识 (Slug) *</label>
            <UiInput v-model="form.slug" mono placeholder="insure-core-cb" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">端点名称 *</label>
            <UiInput v-model="form.name" placeholder="车险核保回执" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">协议模式</label>
            <UiSelect v-model="form.protocol" aria-label="协议模式">
              <option value="mazbri">mazbri (HMAC-SHA256)</option>
              <option value="http_hmac">http_hmac (通用 HMAC)</option>
            </UiSelect>
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">
              {{ editingId ? "签名密钥 (留空保持不变)" : "签名密钥 *" }}
            </label>
            <UiInput v-model="form.secret_key" type="password" secret mono placeholder="whsec_..." />
          </div>
        </div>

        <!-- Generic HTTP HMAC Extra Fields -->
        <div
          v-if="form.protocol === 'http_hmac'"
          class="grid grid-cols-1 gap-4 rounded-lg border border-border bg-surface/50 p-3.5 md:grid-cols-3"
        >
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">签名请求头</label>
            <UiInput v-model="form.signature_header" mono placeholder="X-Signature" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">时间戳请求头</label>
            <UiInput v-model="form.timestamp_header" mono placeholder="X-Timestamp" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">事件 ID 路径</label>
            <UiInput v-model="form.event_id_path" mono placeholder="event_id" />
          </div>
        </div>

        <!-- Ack Preset & Fault Policy -->
        <div class="grid grid-cols-1 gap-4 md:grid-cols-2">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">回执预设</label>
            <UiSelect v-model="form.ack_preset" aria-label="回执预设">
              <option value="insure_core_ack">insure_core_ack (保险核保)</option>
              <option value="bank_risk_ack">bank_risk_ack (银行风控)</option>
              <option value="logistics_edi_ack">logistics_edi_ack (物流 EDI)</option>
              <option value="custom">custom (自定义模板)</option>
            </UiSelect>
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">故障策略</label>
            <UiSelect v-model="form.fault_mode" aria-label="故障策略">
              <option value="always_ack">always_ack (正常确认)</option>
              <option value="fail_first_n_then_ack">fail_first_n_then_ack (前 N 次失败后恢复)</option>
              <option value="always_fail">always_fail (持续失败)</option>
              <option value="probabilistic">probabilistic (概率注入)</option>
            </UiSelect>
          </div>
        </div>

        <div v-if="form.ack_preset === 'custom'" class="space-y-1.5">
          <label class="block text-xs font-medium text-muted-foreground">自定义回执 JSON 模板</label>
          <UiTextarea v-model="form.ack_template_json" :rows="3" mono placeholder="{&quot;code&quot;:&quot;OK&quot;,&quot;eventId&quot;:&quot;{{event_id}}&quot;}" />
        </div>

        <div
          v-if="form.fault_mode === 'fail_first_n_then_ack' || form.fault_mode === 'always_fail'"
          class="grid grid-cols-2 gap-4 rounded-lg border border-border bg-surface/50 p-3.5 md:grid-cols-3"
        >
          <div v-if="form.fault_mode === 'fail_first_n_then_ack'" class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">失败次数 (N)</label>
            <UiInput v-model="form.fail_count" type="number" min="1" mono placeholder="1" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">失败状态码</label>
            <UiInput v-model="form.fail_status" type="number" min="400" max="599" mono placeholder="503" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">失败延迟 (ms)</label>
            <UiInput v-model="form.timeout_delay_ms" type="number" min="0" mono placeholder="0" />
          </div>
        </div>

        <div
          v-if="form.fault_mode === 'probabilistic'"
          class="grid grid-cols-2 gap-4 rounded-lg border border-border bg-surface/50 p-3.5 md:grid-cols-4"
        >
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">错误概率 (0–1)</label>
            <UiInput v-model="form.error_rate" type="number" min="0" max="1" step="0.01" mono placeholder="0.05" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">错误状态码</label>
            <UiInput v-model="form.error_status" type="number" min="400" max="599" mono placeholder="503" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">慢响应概率 (0–1)</label>
            <UiInput v-model="form.slow_rate" type="number" min="0" max="1" step="0.01" mono placeholder="0.1" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">额外延迟 (ms)</label>
            <UiInput v-model="form.slow_delay_ms" type="number" min="0" mono placeholder="500" />
          </div>
        </div>

        <!-- Timing, Security & Retention -->
        <div class="grid grid-cols-2 gap-4 md:grid-cols-4">
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">最小延迟 (ms)</label>
            <UiInput v-model="form.latency_min_ms" type="number" min="0" mono placeholder="0" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">最大延迟 (ms)</label>
            <UiInput v-model="form.latency_max_ms" type="number" min="0" mono placeholder="0" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">时间偏差上限 (秒)</label>
            <UiInput v-model="form.max_skew_secs" type="number" min="0" mono placeholder="300" />
          </div>
          <div class="space-y-1.5">
            <label class="block text-xs font-medium text-muted-foreground">最大保留条数</label>
            <UiInput v-model="form.max_retain_rows" type="number" min="100" mono placeholder="50000" />
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-6">
          <label class="inline-flex cursor-pointer items-center gap-2 text-xs text-foreground">
            <UiSwitch v-model="form.enabled" />
            <span>启用端点</span>
          </label>
          <label class="inline-flex cursor-pointer items-center gap-2 text-xs text-foreground">
            <UiSwitch v-model="form.reject_invalid_sig" />
            <span>验签失败返回 401</span>
          </label>
        </div>
      </div>

      <template #footer>
        <UiButton variant="outline" @click="editorOpen = false">取消</UiButton>
        <UiButton variant="default" :loading="saving" @click="saveEndpoint">保存</UiButton>
      </template>
    </UiDialog>

    <!-- Delivery Forensics Detail Dialog -->
    <UiDialog
      :open="detailOpen"
      title="投递取证详情"
      max-width="3xl"
      @close="detailOpen = false"
    >
      <div v-if="deliveryDetail" class="space-y-4 text-xs">
        <div class="grid grid-cols-2 gap-3 rounded-lg border border-border bg-surface/50 p-3 font-mono sm:grid-cols-3">
          <div><span class="text-muted-foreground">event_id: </span>{{ deliveryDetail.event_id || "-" }}</div>
          <div><span class="text-muted-foreground">次序: </span>#{{ deliveryDetail.attempt_seq }}</div>
          <div><span class="text-muted-foreground">验签: </span>{{ deliveryDetail.sig_status }}</div>
          <div><span class="text-muted-foreground">响应: </span>{{ deliveryDetail.response_status }}</div>
          <div><span class="text-muted-foreground">偏差: </span>{{ deliveryDetail.skew_ms ?? "-" }} ms</div>
          <div><span class="text-muted-foreground">回执号: </span>{{ deliveryDetail.receipt_no || "-" }}</div>
        </div>

        <div v-if="deliveryDetail.sig_error || deliveryDetail.schema_error" class="rounded-md border border-rose-500/30 bg-rose-500/10 p-3 font-mono text-rose-700 dark:text-rose-400">
          {{ deliveryDetail.sig_error || deliveryDetail.schema_error }}
        </div>

        <div class="space-y-1.5">
          <div class="font-medium text-foreground">请求头</div>
          <pre class="max-h-40 overflow-auto rounded-md border border-border bg-muted/40 p-3 font-mono text-[11px]">{{ JSON.stringify(deliveryDetail.request_headers, null, 2) }}</pre>
        </div>

        <div class="space-y-1.5">
          <div class="font-medium text-foreground">请求体</div>
          <pre class="max-h-60 overflow-auto rounded-md border border-border bg-muted/40 p-3 font-mono text-[11px]">{{ formatPayload(deliveryDetail) }}</pre>
        </div>

        <div class="space-y-1.5">
          <div class="font-medium text-foreground">回执响应</div>
          <pre class="max-h-40 overflow-auto rounded-md border border-border bg-muted/40 p-3 font-mono text-[11px]">{{ formatResponseBody(deliveryDetail.response_body) }}</pre>
        </div>
      </div>
      <template #footer>
        <UiButton variant="outline" @click="detailOpen = false">关闭</UiButton>
      </template>
    </UiDialog>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import { Copy, Edit3, Plus, RefreshCw, Trash2, Webhook } from "lucide-vue-next";
import { api } from "../api/workspace";
import type {
  CallbackDeliveryDetail,
  CallbackDeliverySummary,
  CallbackEndpointInput,
  CallbackEndpointReport,
  CallbackEndpointView,
} from "../api/types";
import UiBadge from "../components/ui/UiBadge.vue";
import UiButton from "../components/ui/UiButton.vue";
import UiCard from "../components/ui/UiCard.vue";
import UiDialog from "../components/ui/UiDialog.vue";
import UiInput from "../components/ui/UiInput.vue";
import UiSearchInput from "../components/ui/UiSearchInput.vue";
import UiSelect from "../components/ui/UiSelect.vue";
import UiSwitch from "../components/ui/UiSwitch.vue";
import UiTextarea from "../components/ui/UiTextarea.vue";
import { formatLatencyUs, formatTimeMs } from "../helpers/format";
import { askConfirm } from "../modules/confirm";
import { toast } from "../modules/toast";
import { copyText } from "../utils/clipboard";

const PAGE_SIZE = 50;

const endpoints = ref<CallbackEndpointView[]>([]);
const loading = ref(false);
const searchQuery = ref("");
const selectedId = ref<string | null>(null);
const activeTab = ref<"deliveries" | "report">("deliveries");

const deliveries = ref<CallbackDeliverySummary[]>([]);
const deliveriesTotal = ref(0);
const deliveriesOffset = ref(0);
const deliveriesLoading = ref(false);
const filterEventId = ref("");
const filterSigStatus = ref("");
const filterProductId = ref("");
const filterTenantId = ref("");

const endpointReport = ref<CallbackEndpointReport | null>(null);

const detailOpen = ref(false);
const deliveryDetail = ref<CallbackDeliveryDetail | null>(null);

const editorOpen = ref(false);
const editingId = ref<string | null>(null);
const saving = ref(false);

const form = reactive({
  slug: "",
  name: "",
  enabled: true,
  protocol: "mazbri",
  secret_key: "",
  signature_header: "X-Signature",
  timestamp_header: "X-Timestamp",
  event_id_path: "event_id",
  ack_preset: "insure_core_ack",
  ack_template_json: "",
  fault_mode: "always_ack",
  fail_count: "1",
  fail_status: "503",
  timeout_delay_ms: "0",
  error_rate: "0.05",
  error_status: "503",
  slow_rate: "0.1",
  slow_delay_ms: "500",
  latency_min_ms: "0",
  latency_max_ms: "0",
  max_skew_secs: "300",
  reject_invalid_sig: true,
  max_retain_rows: "50000",
});

const filteredEndpoints = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  if (!q) return endpoints.value;
  return endpoints.value.filter(
    (e) =>
      e.name.toLowerCase().includes(q) ||
      e.slug.toLowerCase().includes(q) ||
      e.protocol.toLowerCase().includes(q),
  );
});

const selectedEndpoint = computed(
  () => endpoints.value.find((e) => e.id === selectedId.value) ?? null,
);

function fullIngestUrl(ep: CallbackEndpointView): string {
  return `${window.location.origin}${ep.ingest_path}`;
}

function formatFaultMode(mode: string): string {
  switch (mode) {
    case "always_ack":
      return "正常确认";
    case "fail_first_n_then_ack":
      return "前 N 次失败";
    case "always_fail":
      return "持续失败";
    case "probabilistic":
      return "概率故障";
    default:
      return mode;
  }
}

function formatAckPreset(preset: string): string {
  switch (preset) {
    case "insure_core_ack":
      return "保险核保回执";
    case "bank_risk_ack":
      return "银行风控回执";
    case "logistics_edi_ack":
      return "物流 EDI 回执";
    case "custom":
      return "自定义模板";
    default:
      return preset;
  }
}

function formatPayload(d: CallbackDeliveryDetail): string {
  if (d.payload_json !== undefined && d.payload_json !== null) {
    return JSON.stringify(d.payload_json, null, 2);
  }
  return d.payload_raw || "";
}

function formatResponseBody(raw?: string | null): string {
  if (!raw) return "";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

async function copyIngestUrl(ep: CallbackEndpointView): Promise<void> {
  const ok = await copyText(fullIngestUrl(ep));
  if (ok) toast.success("已复制接收地址");
}

async function refreshEndpoints(): Promise<void> {
  loading.value = true;
  try {
    endpoints.value = await api.listCallbackEndpoints();
    if (
      selectedId.value &&
      !endpoints.value.some((e) => e.id === selectedId.value)
    ) {
      selectedId.value = null;
    }
    if (!selectedId.value && endpoints.value.length > 0) {
      selectedId.value = endpoints.value[0].id;
    }
    if (selectedId.value) {
      await refreshActiveTab();
    }
  } finally {
    loading.value = false;
  }
}

async function selectEndpoint(id: string): Promise<void> {
  selectedId.value = id;
  endpointReport.value = null;
  await refreshActiveTab();
}

async function loadDeliveries(offset = 0): Promise<void> {
  if (!selectedId.value) return;
  deliveriesLoading.value = true;
  deliveriesOffset.value = offset;
  try {
    const page = await api.listCallbackDeliveries(selectedId.value, {
      limit: PAGE_SIZE,
      offset,
      event_id: filterEventId.value.trim() || undefined,
      sig_status: filterSigStatus.value || undefined,
      product_id: filterProductId.value.trim() || undefined,
      tenant_id: filterTenantId.value.trim() || undefined,
    });
    deliveries.value = page.items;
    deliveriesTotal.value = page.total;
  } finally {
    deliveriesLoading.value = false;
  }
}

async function loadEndpointReport(): Promise<void> {
  if (!selectedId.value) return;
  endpointReport.value = await api.getCallbackEndpointReport(selectedId.value);
}

async function switchToReport(): Promise<void> {
  activeTab.value = "report";
  await loadEndpointReport();
}

async function refreshActiveTab(): Promise<void> {
  if (activeTab.value === "report") {
    await loadEndpointReport();
  } else {
    await loadDeliveries(deliveriesOffset.value);
  }
}

async function openDeliveryDetail(id: number): Promise<void> {
  deliveryDetail.value = await api.getCallbackDelivery(id);
  detailOpen.value = true;
}

async function clearDeliveries(): Promise<void> {
  if (!selectedEndpoint.value) return;
  const confirmed = await askConfirm({
    title: "清空投递记录",
    description: `将删除端点「${selectedEndpoint.value.name}」下的全部投递记录，不可恢复。`,
    confirmText: "清空",
    variant: "destructive",
  });
  if (!confirmed) return;
  await api.clearCallbackDeliveries(selectedEndpoint.value.id);
  toast.success("已清空记录");
  await refreshEndpoints();
}

function openEditor(ep: CallbackEndpointView | null): void {
  if (!ep) {
    editingId.value = null;
    form.slug = "";
    form.name = "";
    form.enabled = true;
    form.protocol = "mazbri";
    form.secret_key = "";
    form.signature_header = "X-Signature";
    form.timestamp_header = "X-Timestamp";
    form.event_id_path = "event_id";
    form.ack_preset = "insure_core_ack";
    form.ack_template_json = "";
    form.fault_mode = "always_ack";
    form.fail_count = "1";
    form.fail_status = "503";
    form.timeout_delay_ms = "0";
    form.error_rate = "0.05";
    form.error_status = "503";
    form.slow_rate = "0.1";
    form.slow_delay_ms = "500";
    form.latency_min_ms = "0";
    form.latency_max_ms = "0";
    form.max_skew_secs = "300";
    form.reject_invalid_sig = true;
    form.max_retain_rows = "50000";
  } else {
    editingId.value = ep.id;
    form.slug = ep.slug;
    form.name = ep.name;
    form.enabled = ep.enabled;
    form.protocol = ep.protocol;
    form.secret_key = "";
    form.signature_header = ep.protocol_config.signature_header || "X-Signature";
    form.timestamp_header = ep.protocol_config.timestamp_header || "X-Timestamp";
    form.event_id_path = ep.protocol_config.event_id_path || "event_id";
    form.ack_preset = ep.ack_preset;
    form.ack_template_json = ep.ack_template_json ?? "";
    form.fault_mode = ep.fault_policy.mode;
    form.fail_count = String(ep.fault_policy.fail_count ?? 1);
    form.fail_status = String(ep.fault_policy.fail_status ?? 503);
    form.timeout_delay_ms = String(ep.fault_policy.timeout_delay_ms ?? 0);
    form.error_rate = String(ep.fault_policy.error_rate ?? 0.05);
    form.error_status = String(ep.fault_policy.error_status ?? 503);
    form.slow_rate = String(ep.fault_policy.slow_rate ?? 0.1);
    form.slow_delay_ms = String(ep.fault_policy.slow_delay_ms ?? 500);
    form.latency_min_ms = String(ep.latency_min_ms);
    form.latency_max_ms = String(ep.latency_max_ms);
    form.max_skew_secs = String(ep.max_skew_secs);
    form.reject_invalid_sig = ep.reject_invalid_sig;
    form.max_retain_rows = String(ep.max_retain_rows);
  }
  editorOpen.value = true;
}

async function saveEndpoint(): Promise<void> {
  if (!form.slug.trim() || !form.name.trim()) {
    toast.error("端点标识与名称为必填项");
    return;
  }
  if (!editingId.value && !form.secret_key.trim()) {
    toast.error("新建端点必须填写签名密钥");
    return;
  }
  const input: CallbackEndpointInput = {
    slug: form.slug.trim(),
    name: form.name.trim(),
    enabled: form.enabled,
    protocol: form.protocol,
    secret_key: form.secret_key.trim() || undefined,
    protocol_config:
      form.protocol === "http_hmac"
        ? {
            signature_header: form.signature_header.trim() || "X-Signature",
            timestamp_header: form.timestamp_header.trim() || "X-Timestamp",
            signature_encoding: "hex",
            event_id_path: form.event_id_path.trim() || null,
          }
        : undefined,
    max_skew_secs: Math.max(0, Number(form.max_skew_secs) || 0),
    reject_invalid_sig: form.reject_invalid_sig,
    ack_preset: form.ack_preset,
    ack_template_json:
      form.ack_preset === "custom" ? form.ack_template_json : null,
    latency_min_ms: Math.max(0, Number(form.latency_min_ms) || 0),
    latency_max_ms: Math.max(0, Number(form.latency_max_ms) || 0),
    fault_policy: {
      mode: form.fault_mode,
      fail_count:
        form.fault_mode === "fail_first_n_then_ack"
          ? Math.max(1, Number(form.fail_count) || 1)
          : undefined,
      fail_status:
        form.fault_mode === "fail_first_n_then_ack" ||
        form.fault_mode === "always_fail"
          ? Number(form.fail_status) || 503
          : undefined,
      timeout_delay_ms:
        form.fault_mode === "fail_first_n_then_ack" ||
        form.fault_mode === "always_fail"
          ? Math.max(0, Number(form.timeout_delay_ms) || 0)
          : undefined,
      error_rate:
        form.fault_mode === "probabilistic"
          ? Number(form.error_rate) || 0
          : undefined,
      error_status:
        form.fault_mode === "probabilistic"
          ? Number(form.error_status) || 503
          : undefined,
      slow_rate:
        form.fault_mode === "probabilistic"
          ? Number(form.slow_rate) || 0
          : undefined,
      slow_delay_ms:
        form.fault_mode === "probabilistic"
          ? Math.max(0, Number(form.slow_delay_ms) || 0)
          : undefined,
    },
    max_retain_rows: Math.max(100, Number(form.max_retain_rows) || 50000),
  };

  saving.value = true;
  try {
    if (editingId.value) {
      await api.updateCallbackEndpoint(editingId.value, input);
      toast.success("端点已更新");
    } else {
      const created = await api.createCallbackEndpoint(input);
      selectedId.value = created.id;
      toast.success("端点已创建");
    }
    editorOpen.value = false;
    await refreshEndpoints();
  } finally {
    saving.value = false;
  }
}

async function removeEndpoint(ep: CallbackEndpointView): Promise<void> {
  const confirmed = await askConfirm({
    title: "删除回调端点",
    description: `将删除端点「${ep.name}」及其全部投递记录，不可恢复。`,
    confirmText: "删除",
    variant: "destructive",
  });
  if (!confirmed) return;
  await api.deleteCallbackEndpoint(ep.id);
  toast.success("端点已删除");
  await refreshEndpoints();
}

onMounted(() => {
  void refreshEndpoints();
});
</script>
