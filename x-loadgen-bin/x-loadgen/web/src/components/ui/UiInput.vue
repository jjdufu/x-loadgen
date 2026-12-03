<template>
  <input
    v-bind="forwardedAttrs"
    :value="displayValue"
    :type="type"
    :disabled="disabled"
    :readonly="readonly"
    :placeholder="placeholder"
    :autocomplete="resolvedAutocomplete"
    :name="resolvedName"
    :autocapitalize="disableTextAssist ? 'off' : undefined"
    :autocorrect="disableTextAssist ? 'off' : undefined"
    :spellcheck="disableTextAssist ? false : undefined"
    :data-lpignore="suppressPasswordManager ? 'true' : undefined"
    :data-1p-ignore="suppressPasswordManager ? 'true' : undefined"
    :data-bwignore="suppressPasswordManager ? 'true' : undefined"
    :data-form-type="suppressPasswordManager ? 'other' : undefined"
    :class="
      cn(
        'flex w-full rounded-md border border-input bg-background text-foreground shadow-sm transition-colors file:border-0 file:bg-transparent file:text-sm file:font-medium placeholder:text-muted-foreground hover:border-border-hover focus-visible:border-ring focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/30 aria-[invalid=true]:border-rose-500 aria-[invalid=true]:focus-visible:ring-rose-500 disabled:cursor-not-allowed disabled:opacity-50',
        size === 'sm' ? 'h-8 px-2.5 py-1 text-xs' : 'h-9 px-3 py-1.5 text-sm',
        mono && 'font-mono text-[13px]',
        props.class,
      )
    "
    @focus="onFocus"
    @blur="onBlur"
    @input="onInput"
    @keydown.enter="onEnterKey"
  />
</template>

<script setup lang="ts">
import { computed, ref, useAttrs, watch } from "vue";
import { cn } from "../../lib/utils";

defineOptions({
  inheritAttrs: false,
});

const props = withDefaults(
  defineProps<{
    modelValue?: string | number | null;
    type?: string;
    placeholder?: string;
    disabled?: boolean;
    readonly?: boolean;
    mono?: boolean;
    size?: "default" | "sm";
    autocomplete?: string;
    /** Treat as a secret field: suppress browser / OS password-manager autofill. */
    secret?: boolean;
    name?: string;
    class?: string;
  }>(),
  {
    modelValue: "",
    type: "text",
    placeholder: undefined,
    disabled: false,
    readonly: false,
    mono: false,
    size: "default",
    autocomplete: undefined,
    secret: false,
    name: undefined,
    class: undefined,
  },
);

const emit = defineEmits<{
  (e: "update:modelValue", value: string): void;
  (e: "blur", event: Event): void;
  (e: "focus", event: Event): void;
}>();

const attrs = useAttrs();
const focused = ref(false);
const draftText = ref(String(props.modelValue ?? ""));

const forwardedAttrs = computed(() => {
  const rest = { ...attrs };
  delete rest.autocomplete;
  delete rest.name;
  delete rest.autocapitalize;
  delete rest.autocorrect;
  delete rest.spellcheck;
  delete rest["data-lpignore"];
  delete rest["data-1p-ignore"];
  delete rest["data-bwignore"];
  delete rest["data-form-type"];
  return rest;
});

const CREDENTIAL_AUTOCOMPLETE = new Set([
  "username",
  "current-password",
  "new-password",
]);

const isCredentialAutofill = computed(() => {
  if (props.secret) return false;
  const ac =
    props.autocomplete ??
    (typeof attrs.autocomplete === "string" ? attrs.autocomplete : undefined);
  return typeof ac === "string" && CREDENTIAL_AUTOCOMPLETE.has(ac);
});

const suppressPasswordManager = computed(
  () => props.secret || (props.type === "password" && !isCredentialAutofill.value),
);

const disableTextAssist = computed(
  () => suppressPasswordManager.value || isCredentialAutofill.value,
);

const resolvedAutocomplete = computed(() => {
  if (suppressPasswordManager.value) return "off";
  if (props.autocomplete !== undefined) return props.autocomplete;
  if (typeof attrs.autocomplete === "string") return attrs.autocomplete;
  return "off";
});

const resolvedName = computed(() => {
  if (props.name !== undefined && props.name !== "") return props.name;
  if (typeof attrs.name === "string" && attrs.name !== "") return attrs.name;
  return suppressPasswordManager.value ? "xlg-secret-field" : undefined;
});

const displayValue = computed(() => {
  if (focused.value && props.type === "number") {
    return draftText.value;
  }
  return String(props.modelValue ?? "");
});

watch(
  () => props.modelValue,
  (next) => {
    if (!focused.value) {
      draftText.value = String(next ?? "");
    }
  },
);

function onFocus(event: Event): void {
  focused.value = true;
  draftText.value = String(props.modelValue ?? "");
  emit("focus", event);
}

function onBlur(event: Event): void {
  if (props.type === "number" && draftText.value.trim() === "") {
    emit("update:modelValue", "");
  }
  focused.value = false;
  draftText.value = String(props.modelValue ?? "");
  emit("blur", event);
}

function onEnterKey(): void {
  if (props.type === "number" && draftText.value.trim() === "") {
    emit("update:modelValue", "");
  }
}

function onInput(event: Event): void {
  const raw = (event.target as HTMLInputElement).value;
  draftText.value = raw;
  if (props.type === "number" && raw.trim() === "") {
    return;
  }
  emit("update:modelValue", raw);
}
</script>
