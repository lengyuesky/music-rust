<script setup lang="ts">
const props = withDefaults(defineProps<{ name: string; size?: number }>(), { size: 20 })
const paths: Record<string, string> = {
  music: 'M9 18V5l12-2v13M9 18a3 3 0 1 1-3-3c1.7 0 3 1.3 3 3Zm12-2a3 3 0 1 1-3-3c1.7 0 3 1.3 3 3Z',
  discover: 'm16.5 7.5-3 6-6 3 3-6 6-3ZM22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0Z',
  playlist: 'M4 5h12M4 10h12M4 15h7m6-2v7m-3.5-3.5h7',
  heart: 'M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1.1-1.1a5.5 5.5 0 0 0-7.8 7.8L12 21l8.8-8.6a5.5 5.5 0 0 0 0-7.8Z',
  chart: 'M4 20V11m8 9V4m8 16v-7',
  user: 'M20 21v-2a7 7 0 0 0-7-7h-2a7 7 0 0 0-7 7v2M16 5a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z',
  overview: 'M3 3h7v7H3zm11 0h7v7h-7zM3 14h7v7H3zm11 0h7v7h-7z',
  plugin: 'M8 3v4m8-4v4M6 7h12v5a6 6 0 0 1-12 0V7zm6 11v4',
  source: 'M4 17h3v-6h4v-7h3v12h3v-7h3',
  client: 'M3 4h18v12H3V4Zm5 16h8m-4-4v4M7 8h4m-4 4h7',
  chevronRight: 'm9 5 7 7-7 7',
  bolt: 'M13 2 4 14h7l-1 8 9-12h-7l1-8Z', shield: 'M12 3 4 6v6c0 5 3.4 8 8 9 4.6-1 8-4 8-9V6l-8-3Z', swap: 'M7 4 3 8l4 4M3 8h14m0 4 4 4-4 4m4-4H7',
  settings: 'M12 8a4 4 0 1 1 0 8 4 4 0 0 1 0-8Zm0-6 2 3 3-.2 1 3 2 2-1 3 .2 3-3 1-2 3-3-1-3 .2-1-3-3-2 1-3-.2-3 3-1L9 2Z',
  play: 'm8 4 12 8-12 8V4Z', pause: 'M7 4v16M17 4v16', prev: 'M5 4v16m14-16-11 8 11 8V4Z', next: 'M19 4v16M5 4l11 8-11 8V4Z',
  volume: 'm11 4-6 5H2v6h3l6 5V4Zm5 4a6 6 0 0 1 0 8m3-11a10 10 0 0 1 0 14', mute: 'm11 4-6 5H2v6h3l6 5V4Zm5 5 6 6m0-6-6 6',
  menu: 'M3 5h18M3 12h18M3 19h18', close: 'm5 5 14 14M19 5 5 19', more: 'M5 12h.01M12 12h.01M19 12h.01',
  sun: 'M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5M17.5 17.5 19 19M5 19l1.5-1.5M17.5 6.5 19 5M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z',
  moon: 'M21 13a9 9 0 0 1-10-10 9 9 0 1 0 10 10Z', search: 'm21 21-5-5M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z',
  queue: 'M3 5h16M3 10h16M3 15h10m5-2 5 4-5 4v-8Z', lyrics: 'M4 4h16v16H4V4Zm4 5h8m-8 4h6m-6 4h4',
  order: 'M4 7h15m-4-4 4 4-4 4M20 17H5m4-4-4 4 4 4', repeat: 'm17 2 4 4-4 4M3 11V9a3 3 0 0 1 3-3h15m-14 16-4-4 4-4m14-1v2a3 3 0 0 1-3 3H3M12 9v6',
  shuffle: 'M3 5h3l12 14h3m-4-4 4 4-4 4M3 19h3L18 5h3m-4-4 4 4-4 4', copy: 'M9 9h12v12H9V9ZM15 5V3H3v12h2',
  back: 'm12 5-7 7 7 7M5 12h16', upload: 'M12 16V3m-5 5 5-5 5 5M3 16v5h18v-5', refresh: 'M21 5v6h-6M3 19v-6h6M5.5 6a8 8 0 0 1 13.2-1L21 11M3 13l2.3 6A8 8 0 0 0 18.5 18',
}
</script>
<template><svg :width="props.size" :height="props.size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path :d="paths[props.name] || paths.music" /></svg></template>
