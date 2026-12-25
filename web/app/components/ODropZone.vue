<script setup lang="ts">
/** Shown while files are held over the window of the application, which opens them in the viewer once dropped. */
const held = ref<{ over: boolean; ok?: boolean }>({ over: false })
const onDrag = (e: Event) => (held.value = (e as CustomEvent).detail)
onMounted(() => addEventListener('omni:drag', onDrag))
onBeforeUnmount(() => removeEventListener('omni:drag', onDrag))
</script>

<template>
  <div v-if="held.over" class="pointer-events-none fixed inset-0 z-100 grid place-items-center bg-default/80 p-6 backdrop-blur-sm">
    <div class="flex max-w-md flex-col items-center gap-3 rounded-xl border-2 border-dashed p-10 text-center" :class="held.ok ? 'border-primary' : 'border-error'">
      <UIcon :name="held.ok ? 'i-ri-drag-drop-line' : 'i-ri-forbid-line'" class="size-10" :class="held.ok ? 'text-primary' : 'text-error'" />
      <p class="text-lg font-semibold text-highlighted">{{ held.ok ? 'Dépose pour ouvrir dans la visionneuse' : 'Fichier non pris en charge' }}</p>
      <p class="text-sm text-muted">omni ouvre les modèles .mdl, les paquets .gma et les dossiers.</p>
    </div>
  </div>
</template>
