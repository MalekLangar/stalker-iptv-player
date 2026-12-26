<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';

  interface Props {
    totalCount: number;
    itemHeight: number;
    overscan?: number;
    getItem: (index: number) => T | undefined;
    getKey?: (item: T | undefined, index: number) => string | number;
    onRangeChange?: (startIndex: number, endIndex: number) => void;
    onNearEnd?: () => void;
    row: Snippet<[item: T | undefined, index: number]>;
  }

  let {
    totalCount,
    itemHeight,
    overscan = 4,
    getItem,
    getKey,
    onRangeChange,
    onNearEnd,
    row,
  }: Props = $props();

  let viewportEl: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let viewportHeight = $state(600);

  let totalHeight = $derived(totalCount * itemHeight);
  let startIndex = $derived(
    Math.max(0, Math.floor(scrollTop / itemHeight) - overscan)
  );
  let visibleCount = $derived(
    Math.ceil(viewportHeight / itemHeight) + overscan * 2
  );
  let endIndex = $derived(
    Math.min(totalCount, startIndex + visibleCount)
  );

  let visibleIndices = $derived.by(() => {
    const arr: number[] = [];
    for (let i = startIndex; i < endIndex; i++) {
      arr.push(i);
    }
    return arr;
  });

  function checkNearEnd(el: HTMLDivElement | undefined) {
    if (!el || totalCount === 0) return;
    if (el.scrollTop + el.clientHeight >= el.scrollHeight - 200) {
      onNearEnd?.();
    }
  }

  $effect(() => {
    const s = startIndex;
    const e = endIndex;
    const count = totalCount;
    onRangeChange?.(s, e);
    if (count > 0) {
      checkNearEnd(viewportEl);
    }
  });

  $effect(() => {
    if (!viewportEl) return;
    const ro = new ResizeObserver((entries) => {
      for (const entry of entries) {
        viewportHeight = entry.contentRect.height;
      }
    });
    ro.observe(viewportEl);
    return () => ro.disconnect();
  });

  function handleScroll(e: Event) {
    const el = e.currentTarget as HTMLDivElement;
    scrollTop = el.scrollTop;
    checkNearEnd(el);
  }

  export function scrollToTop() {
    if (viewportEl) {
      viewportEl.scrollTop = 0;
      scrollTop = 0;
    }
  }
</script>

<div
  bind:this={viewportEl}
  onscroll={handleScroll}
  class="relative h-full min-h-0 w-full overflow-y-auto overflow-x-hidden overscroll-contain"
>
  <div style="height: {totalHeight}px; position: relative; width: 100%;">
    {#each visibleIndices as idx (getKey ? getKey(getItem(idx), idx) : idx)}
      <div
        style="position: absolute; top: {idx * itemHeight}px; left: 0; right: 0; height: {itemHeight}px;"
      >
        {@render row(getItem(idx), idx)}
      </div>
    {/each}
  </div>
</div>
