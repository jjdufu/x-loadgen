<template>
  <div class="min-h-0 w-full flex-1 overflow-y-auto bg-background">
    <div class="mx-auto max-w-6xl space-y-6 p-4 sm:p-6 lg:p-8">
      <!-- Balanced 2-Column Shadcn Card Grid -->
      <div class="grid grid-cols-1 gap-6 lg:grid-cols-2">
        <!-- Card 1: Light / Black Theme Switcher -->
        <UiCard class="flex flex-col justify-between space-y-5 p-4 sm:p-6">
          <div class="space-y-1.5">
            <h2 class="text-base font-semibold tracking-tight text-foreground">
              外观模式
            </h2>
            <p class="text-xs text-muted-foreground leading-relaxed">
              默认自动跟随操作系统配色方案，也可手动固定为浅色或纯黑模式。
            </p>
          </div>

          <!-- Visual Mini-Window Previews: System, Light, & Black -->
          <div class="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <!-- System Preview -->
            <button
              type="button"
              class="group cursor-pointer rounded-xl border-2 p-2.5 text-left transition-colors duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              :class="
                isFollowingSystem
                  ? 'border-foreground bg-accent hover:bg-accent-hover'
                  : 'border-border hover:border-border-hover hover:bg-accent-soft-hover active:bg-active-bg'
              "
              @click="resetToSystemTheme"
            >
              <div class="grid grid-cols-2 overflow-hidden rounded-lg border border-border shadow-sm">
                <div class="bg-white p-2.5 space-y-1.5 border-r border-zinc-200">
                  <div class="h-2 w-8 rounded bg-zinc-900" />
                  <div class="h-2 w-10 rounded bg-zinc-200" />
                  <div class="h-5 rounded border border-zinc-200 bg-zinc-50" />
                </div>
                <div class="bg-[#09090b] p-2.5 space-y-1.5">
                  <div class="h-2 w-8 rounded bg-zinc-100" />
                  <div class="h-2 w-10 rounded bg-zinc-800" />
                  <div class="h-5 rounded border border-zinc-800 bg-zinc-900" />
                </div>
              </div>
              <div class="mt-2.5 flex items-center justify-between px-0.5">
                <span class="inline-flex items-center gap-1.5 text-sm font-medium text-foreground">
                  <Monitor class="h-3.5 w-3.5" />
                  <span>跟随系统</span>
                </span>
                <Check
                  v-if="isFollowingSystem"
                  class="h-4 w-4 text-foreground"
                />
              </div>
            </button>

            <!-- Light Preview -->
            <button
              type="button"
              class="group cursor-pointer rounded-xl border-2 p-2.5 text-left transition-colors duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              :class="
                !isFollowingSystem && effectiveTheme === 'light'
                  ? 'border-foreground bg-accent hover:bg-accent-hover'
                  : 'border-border hover:border-border-hover hover:bg-accent-soft-hover active:bg-active-bg'
              "
              @click="setThemeMode('light')"
            >
              <div class="overflow-hidden rounded-lg border border-zinc-200 bg-white p-2.5 space-y-1.5 shadow-sm">
                <div class="flex items-center justify-between">
                  <div class="h-2 w-10 rounded bg-zinc-900" />
                  <div class="h-2 w-6 rounded bg-zinc-900" />
                </div>
                <div class="h-2 w-4/5 rounded bg-zinc-200" />
                <div class="grid grid-cols-2 gap-1.5">
                  <div class="h-5 rounded border border-zinc-200 bg-zinc-50" />
                  <div class="h-5 rounded border border-zinc-200 bg-zinc-50" />
                </div>
              </div>
              <div class="mt-2.5 flex items-center justify-between px-0.5">
                <span class="inline-flex items-center gap-1.5 text-sm font-medium text-foreground">
                  <Sun class="h-3.5 w-3.5" />
                  <span>浅色</span>
                </span>
                <Check
                  v-if="!isFollowingSystem && effectiveTheme === 'light'"
                  class="h-4 w-4 text-foreground"
                />
              </div>
            </button>

            <!-- Black Preview -->
            <button
              type="button"
              class="group cursor-pointer rounded-xl border-2 p-2.5 text-left transition-colors duration-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              :class="
                !isFollowingSystem && effectiveTheme === 'black'
                  ? 'border-foreground bg-accent hover:bg-accent-hover'
                  : 'border-border hover:border-border-hover hover:bg-accent-soft-hover active:bg-active-bg'
              "
              @click="setThemeMode('black')"
            >
              <div class="overflow-hidden rounded-lg border border-zinc-800 bg-[#09090b] p-2.5 space-y-1.5 shadow-sm">
                <div class="flex items-center justify-between">
                  <div class="h-2 w-10 rounded bg-zinc-100" />
                  <div class="h-2 w-6 rounded bg-zinc-100" />
                </div>
                <div class="h-2 w-4/5 rounded bg-zinc-800" />
                <div class="grid grid-cols-2 gap-1.5">
                  <div class="h-5 rounded border border-zinc-800 bg-zinc-900" />
                  <div class="h-5 rounded border border-zinc-800 bg-zinc-900" />
                </div>
              </div>
              <div class="mt-2.5 flex items-center justify-between px-0.5">
                <span class="inline-flex items-center gap-1.5 text-sm font-medium text-foreground">
                  <Moon class="h-3.5 w-3.5" />
                  <span>纯黑</span>
                </span>
                <Check
                  v-if="!isFollowingSystem && effectiveTheme === 'black'"
                  class="h-4 w-4 text-foreground"
                />
              </div>
            </button>
          </div>

          <div
            class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-surface/60 px-3.5 py-2.5 text-xs"
          >
            <span class="text-muted-foreground">
              当前策略：
              <strong class="font-medium text-foreground">
                {{
                  isFollowingSystem
                    ? `跟随系统（${effectiveTheme === "black" ? "纯黑" : "浅色"}）`
                    : `固定为${effectiveTheme === "black" ? "纯黑" : "浅色"}`
                }}
              </strong>
            </span>
          </div>
        </UiCard>

        <!-- Card 2: Instance Capacity -->
        <UiCard class="flex flex-col justify-between space-y-5 p-4 sm:p-6">
          <div class="space-y-1.5">
            <h2 class="text-base font-semibold tracking-tight text-foreground">
              实例规格
            </h2>
            <p class="text-xs text-muted-foreground leading-relaxed">
              当前守护进程的版本、鉴权状态及全局发压安全护栏配置。
            </p>
          </div>

          <div v-if="serverMeta" class="grid grid-cols-2 gap-3.5">
            <div class="rounded-lg border border-border bg-surface/50 p-4 space-y-1">
              <div class="text-xs text-muted-foreground">服务端版本</div>
              <div class="font-mono text-base font-semibold text-foreground tabular-nums">
                v{{ serverMeta.version }}
              </div>
            </div>
            <div class="rounded-lg border border-border bg-surface/50 p-4 space-y-1">
              <div class="text-xs text-muted-foreground">鉴权状态</div>
              <div class="text-sm font-semibold text-foreground">
                {{ serverMeta.auth_required ? "口令保护已启用" : "免密模式 (--no-auth)" }}
              </div>
            </div>
            <div class="rounded-lg border border-border bg-surface/50 p-4 space-y-1">
              <div class="text-xs text-muted-foreground">全局 QPS 上限</div>
              <div class="font-mono text-base font-semibold text-foreground tabular-nums">
                {{ serverMeta.max_qps ?? "未限制" }}
              </div>
            </div>
            <div class="rounded-lg border border-border bg-surface/50 p-4 space-y-1">
              <div class="text-xs text-muted-foreground">全局并发上限</div>
              <div class="font-mono text-base font-semibold text-foreground tabular-nums">
                {{ serverMeta.max_concurrency ?? "未限制" }}
              </div>
            </div>
          </div>
        </UiCard>
      </div>

      <!-- Card: Log Rotation & Retention -->
      <UiCard class="p-4 sm:p-6 space-y-4">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <h2 class="text-base font-semibold tracking-tight text-foreground">
            日志策略
          </h2>
          <UiButton
            variant="default"
            size="sm"
            :disabled="logSaving"
            @click="saveLogPolicy"
          >
            {{ logSaving ? "保存中..." : "保存" }}
          </UiButton>
        </div>

        <form
          class="grid grid-cols-1 gap-4 sm:grid-cols-2"
          @submit.prevent="saveLogPolicy"
        >
          <div class="space-y-1.5">
            <label
              for="log-rotate-hours"
              class="block text-xs font-medium text-muted-foreground"
            >
              压缩间隔 (小时)
            </label>
            <UiInput
              id="log-rotate-hours"
              :model-value="String(logRotateHours)"
              type="number"
              mono
              placeholder="1"
              @update:model-value="(v) => (logRotateHours = Number(v))"
            />
          </div>
          <div class="space-y-1.5">
            <label
              for="log-retain-hours"
              class="block text-xs font-medium text-muted-foreground"
            >
              保留时长 (小时)
            </label>
            <UiInput
              id="log-retain-hours"
              :model-value="String(logRetainHours)"
              type="number"
              mono
              placeholder="3"
              @update:model-value="(v) => (logRetainHours = Number(v))"
            />
          </div>
        </form>
      </UiCard>

      <!-- Card 3: Keyboard Shortcut Management -->
      <UiCard class="space-y-4 p-4 sm:p-6">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="space-y-1">
            <h2 class="text-base font-semibold tracking-tight text-foreground">
              快捷键管理
            </h2>
            <p class="text-xs text-muted-foreground leading-relaxed">
              点击键位按钮即可录制新组合键（需包含 Ctrl / ⌘ 或 Alt）；录制时按 Esc 取消，按 Backspace 清空禁用。
            </p>
          </div>
          <UiButton variant="outline" size="sm" @click="handleResetShortcuts">
            <RotateCcw class="h-3.5 w-3.5" />
            <span>恢复默认</span>
          </UiButton>
        </div>

        <div class="divide-y divide-border overflow-hidden rounded-lg border border-border">
          <div
            v-for="item in SHORTCUT_DEFINITIONS"
            :key="item.id"
            class="flex flex-wrap items-center justify-between gap-3 bg-background px-4 py-3"
          >
            <div class="min-w-0 space-y-0.5">
              <div class="text-sm font-medium text-foreground">
                {{ item.label }}
              </div>
              <div class="text-xs text-muted-foreground">
                {{ item.description }}
              </div>
            </div>

            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="inline-flex h-8 min-w-[128px] cursor-pointer items-center justify-center rounded-md border px-3 font-mono text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                :class="
                  recordingShortcutId === item.id
                    ? 'border-foreground bg-accent text-foreground font-semibold hover:bg-accent-hover'
                    : shortcutBindings[item.id]
                      ? 'border-border bg-surface text-foreground hover:border-border-hover hover:bg-hover-bg active:bg-active-bg'
                      : 'border-dashed border-border text-muted-foreground hover:border-border-hover hover:bg-hover-bg hover:text-foreground active:bg-active-bg'
                "
                @click="toggleRecord(item.id)"
              >
                {{
                  recordingShortcutId === item.id
                    ? "请按下组合键..."
                    : formatBindingDisplay(shortcutBindings[item.id])
                }}
              </button>

              <UiButton
                v-if="shortcutBindings[item.id]"
                variant="ghost"
                size="icon-sm"
                title="清空快捷键"
                aria-label="清空快捷键"
                @click="handleClearShortcut(item.id)"
              >
                <X class="h-3.5 w-3.5" />
              </UiButton>
            </div>
          </div>
        </div>
      </UiCard>

      <!-- Card 4: Security / Admin Password -->
      <UiCard class="p-4 sm:p-6 space-y-5">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <h2 class="text-base font-semibold tracking-tight text-foreground">
            修改密码
          </h2>
          <div v-if="authRequired" class="flex items-center gap-2">
            <UiButton
              v-if="newToken"
              variant="outline"
              size="sm"
              @click="handleCopyNew"
            >
              <Copy class="h-3.5 w-3.5" />
              <span>复制</span>
            </UiButton>
            <UiButton
              variant="outline"
              size="sm"
              @click="handleGenerate"
            >
              <Dices class="h-3.5 w-3.5" />
              <span>随机生成</span>
            </UiButton>
          </div>
        </div>

        <div
          v-if="!authRequired"
          class="rounded-lg border border-border bg-surface/50 px-4 py-3 text-sm text-muted-foreground"
        >
          当前为 <code class="rounded bg-muted px-1.5 py-0.5 font-mono text-xs text-foreground">--no-auth</code> 免密模式
        </div>

        <form v-else class="space-y-4" @submit.prevent="changePwd">
          <input
            type="text"
            name="username"
            autocomplete="username"
            value="admin"
            readonly
            tabindex="-1"
            aria-hidden="true"
            class="sr-only"
          />
          <div class="grid grid-cols-1 gap-4 md:grid-cols-3">
            <div class="space-y-1.5">
              <label
                :for="oldInputId"
                class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
              >
                当前密码
              </label>
              <div class="relative">
                <UiInput
                  :id="oldInputId"
                  v-model="oldToken"
                  :type="showOld ? 'text' : 'password'"
                  mono
                  name="current-password"
                  autocomplete="current-password"
                  placeholder="••••••••"
                  :aria-invalid="errorField === 'old'"
                  class="pr-9"
                  @update:model-value="clearFieldError('old')"
                />
                <button
                  type="button"
                  aria-label="显示当前密码"
                  class="absolute right-1.5 top-1/2 inline-flex h-6 w-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-hover-bg hover:text-foreground active:bg-active-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
                  @click="showOld = !showOld"
                >
                  <EyeOff v-if="showOld" class="h-3.5 w-3.5" />
                  <Eye v-else class="h-3.5 w-3.5" />
                </button>
              </div>
              <p v-if="errorField === 'old'" class="text-xs text-rose-600 dark:text-rose-400">
                {{ errorMessage }}
              </p>
            </div>

            <div class="space-y-1.5">
              <label
                :for="newInputId"
                class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
              >
                新密码
              </label>
              <div class="relative">
                <UiInput
                  :id="newInputId"
                  v-model="newToken"
                  :type="showNew ? 'text' : 'password'"
                  mono
                  name="new-password"
                  autocomplete="new-password"
                  placeholder="••••••••"
                  :aria-invalid="errorField === 'new'"
                  class="pr-9"
                  @update:model-value="clearFieldError('new')"
                />
                <button
                  type="button"
                  aria-label="显示新密码"
                  class="absolute right-1.5 top-1/2 inline-flex h-6 w-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-hover-bg hover:text-foreground active:bg-active-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
                  @click="showNew = !showNew"
                >
                  <EyeOff v-if="showNew" class="h-3.5 w-3.5" />
                  <Eye v-else class="h-3.5 w-3.5" />
                </button>
              </div>
              <p v-if="errorField === 'new'" class="text-xs text-rose-600 dark:text-rose-400">
                {{ errorMessage }}
              </p>
            </div>

            <div class="space-y-1.5">
              <label
                :for="confirmInputId"
                class="block text-xs font-medium text-muted-foreground whitespace-nowrap"
              >
                确认新密码
              </label>
              <div class="relative">
                <UiInput
                  :id="confirmInputId"
                  v-model="confirmToken"
                  :type="showNew ? 'text' : 'password'"
                  mono
                  name="confirm-password"
                  autocomplete="new-password"
                  placeholder="••••••••"
                  :aria-invalid="errorField === 'confirm'"
                  class="pr-9"
                  @update:model-value="clearFieldError('confirm')"
                />
                <button
                  type="button"
                  aria-label="显示确认新密码"
                  class="absolute right-1.5 top-1/2 inline-flex h-6 w-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-hover-bg hover:text-foreground active:bg-active-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
                  @click="showNew = !showNew"
                >
                  <EyeOff v-if="showNew" class="h-3.5 w-3.5" />
                  <Eye v-else class="h-3.5 w-3.5" />
                </button>
              </div>
              <p v-if="errorField === 'confirm'" class="text-xs text-rose-600 dark:text-rose-400">
                {{ errorMessage }}
              </p>
            </div>
          </div>

          <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
            <span class="text-xs text-muted-foreground">
              ≥ 24 位可见 ASCII
            </span>
            <UiButton
              variant="default"
              size="sm"
              type="submit"
              :loading="saving"
            >
              保存
            </UiButton>
          </div>
        </form>
      </UiCard>
    </div>
  </div>
</template>

<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, useId } from "vue";
import {
  Check,
  Copy,
  Dices,
  Eye,
  EyeOff,
  Monitor,
  Moon,
  RotateCcw,
  Sun,
  X,
} from "lucide-vue-next";
import { api } from "../api/workspace";
import UiButton from "../components/ui/UiButton.vue";
import UiCard from "../components/ui/UiCard.vue";
import UiInput from "../components/ui/UiInput.vue";
import {
  generateStrongToken,
  validateNewAdminToken,
} from "../helpers/password";
import { canProgrammaticallyFocus } from "../modules/activity";
import {
  SHORTCUT_DEFINITIONS,
  captureBindingFromEvent,
  clearShortcutBinding,
  formatBindingDisplay,
  recordingShortcutId,
  resetAllShortcuts,
  setShortcutBinding,
  shortcutBindings,
  type ShortcutId,
} from "../modules/shortcuts";
import {
  effectiveTheme,
  isFollowingSystem,
  resetToSystemTheme,
  setThemeMode,
} from "../modules/theme";
import { getCachedMe, setCachedMe } from "../modules/auth";
import { toast } from "../modules/toast";
import { refreshMeta, serverMeta } from "../stores/workspace";
import { copyText } from "../utils/clipboard";

const oldInputId = useId();
const newInputId = useId();
const confirmInputId = useId();

const authRequired = ref(false);
const oldToken = ref("");
const newToken = ref("");
const confirmToken = ref("");
const showOld = ref(false);
const showNew = ref(false);
const saving = ref(false);
const errorField = ref<"old" | "new" | "confirm" | null>(null);
const errorMessage = ref("");
const logRotateHours = ref(1);
const logRetainHours = ref(3);
const logSaving = ref(false);

function clearFieldError(field: "old" | "new" | "confirm"): void {
  if (errorField.value === field) {
    errorField.value = null;
    errorMessage.value = "";
  }
}

function toggleRecord(id: ShortcutId): void {
  recordingShortcutId.value = recordingShortcutId.value === id ? null : id;
}

function handleClearShortcut(id: ShortcutId): void {
  if (recordingShortcutId.value === id) {
    recordingShortcutId.value = null;
  }
  clearShortcutBinding(id);
  toast.info("已清空该快捷键");
}

function handleResetShortcuts(): void {
  recordingShortcutId.value = null;
  resetAllShortcuts();
  toast.success("已恢复默认快捷键");
}

function handleRecorderKeydown(e: KeyboardEvent): void {
  if (!canProgrammaticallyFocus()) return;
  const targetId = recordingShortcutId.value;
  if (!targetId) return;

  e.preventDefault();
  e.stopPropagation();

  if (e.key === "Escape") {
    recordingShortcutId.value = null;
    return;
  }

  if (
    (e.key === "Backspace" || e.key === "Delete") &&
    !e.ctrlKey &&
    !e.metaKey &&
    !e.altKey
  ) {
    clearShortcutBinding(targetId);
    recordingShortcutId.value = null;
    toast.info("已清空该快捷键");
    return;
  }

  const captured = captureBindingFromEvent(e);
  if (!captured.binding) {
    if (captured.reason === "needs_modifier") {
      toast.error("请组合 Ctrl / ⌘ 或 Alt 键设置快捷键");
    }
    return;
  }

  const res = setShortcutBinding(targetId, captured.binding);
  if (!res.ok) {
    toast.error(`快捷键与「${res.conflictLabel}」冲突`);
    return;
  }

  recordingShortcutId.value = null;
  toast.success(`已更新为 ${formatBindingDisplay(captured.binding)}`);
}

onMounted(async () => {
  window.addEventListener("keydown", handleRecorderKeydown, true);
  await refreshMeta();
  const me = await getCachedMe();
  authRequired.value = me.auth_required;
  try {
    const logSettings = await api.getLogSettings();
    logRotateHours.value = logSettings.rotate_hours;
    logRetainHours.value = logSettings.retain_hours;
  } catch {
    // Keep defaults if settings fetch fails
  }
});

async function saveLogPolicy(): Promise<void> {
  const rotate = Math.trunc(Number(logRotateHours.value));
  const retain = Math.trunc(Number(logRetainHours.value));
  if (!Number.isFinite(rotate) || rotate < 1 || rotate > 168) {
    toast.error("压缩间隔须在 1 到 168 小时之间");
    return;
  }
  if (!Number.isFinite(retain) || retain < 1 || retain > 8760) {
    toast.error("保留时长须在 1 到 8760 小时之间");
    return;
  }
  logSaving.value = true;
  try {
    const saved = await api.updateLogSettings({
      rotate_hours: rotate,
      retain_hours: retain,
    });
    logRotateHours.value = saved.rotate_hours;
    logRetainHours.value = saved.retain_hours;
    toast.success("日志策略已保存");
  } catch {
    toast.error("保存失败");
  } finally {
    logSaving.value = false;
  }
}

onBeforeUnmount(() => {
  recordingShortcutId.value = null;
  window.removeEventListener("keydown", handleRecorderKeydown, true);
});

function handleGenerate(): void {
  const generated = generateStrongToken(32);
  newToken.value = generated;
  confirmToken.value = generated;
  showNew.value = true;
  errorField.value = null;
  errorMessage.value = "";
  toast.info("已生成 32 位高强度随机口令，请妥善保存");
}

async function handleCopyNew(): Promise<void> {
  if (!newToken.value) return;
  if (await copyText(newToken.value)) {
    toast.success("已复制");
  } else {
    toast.error("复制失败");
  }
}

async function changePwd(): Promise<void> {
  const trimmedOld = oldToken.value.trim();
  const err = validateNewAdminToken(
    newToken.value,
    trimmedOld,
    confirmToken.value,
  );
  if (err) {
    errorField.value = err.field;
    errorMessage.value = err.message;
    return;
  }
  errorField.value = null;
  errorMessage.value = "";
  if (showOld.value || showNew.value) {
    showOld.value = false;
    showNew.value = false;
    await nextTick();
  }
  saving.value = true;
  try {
    await api.changePassword(trimmedOld, newToken.value);
    setCachedMe({
      auth_required: true,
      must_change_password: false,
    });
    toast.success("口令已更新");
    oldToken.value = "";
    newToken.value = "";
    confirmToken.value = "";
  } finally {
    saving.value = false;
  }
}
</script>
