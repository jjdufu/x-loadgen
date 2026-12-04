<template>
  <div
    :class="
      cn(
        'rounded-[10px] border border-border/75 bg-card text-card-foreground shadow-[var(--card-shadow)]',
        props.class,
      )
    "
  >
    <slot />
  </div>
</template>

<script setup lang="ts">
import { cn } from "../../lib/utils";

const props = defineProps<{
  class?: string;
}>();
</script>
