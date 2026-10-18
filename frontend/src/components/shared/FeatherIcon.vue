<script setup lang="ts">
import { computed } from 'vue';
import { featherIcons } from './featherIcons';

const props = withDefaults(
  defineProps<{
    name: string;
    size?: number;
    strokeWidth?: number;
  }>(),
  {
    size: 16,
    strokeWidth: 2,
  },
);

const icon = computed(() => {
  const template = featherIcons[props.name];
  if (template === undefined) return null;
  return template
    .replace('width="24"', `width="${props.size}"`)
    .replace('height="24"', `height="${props.size}"`)
    .replace('stroke-width="2"', `stroke-width="${props.strokeWidth}"`);
});
</script>

<template>
  <span
    v-if="icon"
    class="feather-icon"
    :style="{ display: 'inline-flex', width: size + 'px', height: size + 'px', flexShrink: 0 }"
    v-html="icon"
  />
</template>

<style>
.feather-icon {
  color: inherit;
}
.feather-icon svg {
  display: block;
}
</style>
