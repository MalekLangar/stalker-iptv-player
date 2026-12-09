<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';

  interface Props {
    totalCount: number;
    getItem: (index: number) => T | undefined;
    minColumnWidth?: number;
    rowHeight?: number;
    gap?: number;
    overscanRows?: number;
    initialScrollTop?: number;
    onRangeChange?: (startIndex: number, endIndex: number) => void;
    onNearEnd?: () => void;
    card: Snippet<[item: T | undefined, index: number]>;
  }

  let {
    totalCount,
    getItem,
    minColumnWidth = 175,
    rowHeight = 290,
    gap = 14,
    overscanRows = 1,
    initialScrollTop = 0,
    onRangeChange,
    onNearEnd,
    card,
  }: Props = $props();

  let containerEl: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let containerWidth = $state(900);
  let containerHeight = $state(650);
  let initialApplied = false;

  let columns = $derived(
    Math.max(2, Math.floor((containerWidth + gap) / (minColumnWidth + gap)))
  );
  let totalRows = $derived(Math.ceil(totalCount / columns));
  let totalHeight = $derived(totalRows * rowHeight);

  let startRow = $derived(
    Math.max(0, Math.floor(scrollTop / rowHeight) - overscanRows)
  );
  let endRow = $derived(
    Math.min(
      totalRows,
      Math.ceil((scrollTop + containerHeight) / rowHeight) + overscanRows
    )
  );

  let visibleRows = $derived.by(() => {
    const rows: number[] = [];
    for (let r = startRow; r < endRow; r++) {
      rows.push(r);
    }
    return rows;
  });

  $effect(() => {
    const sIdx = startRow * columns;
    const eIdx = Math.min(totalCount, endRow * columns);
    onRangeChange?.(sIdx, eIdx);
    if (totalRows > 0 && endRow >= totalRows - 1) {
      onNearEnd?.();
    }
  });

  $effect(() => {
    if (!containerEl) return;
    const ro = new ResizeObserver((entries) => {
      for (const entry of entries) {
        containerWidth = entry.contentRect.width;
        containerHeight = entry.contentRect.height;
        if (!initialApplied && initialScrollTop > 0 && entry.contentRect.height > 0 && containerEl) {
          initialApplied = true;
          containerEl.scrollTop = initialScrollTop;
          scrollTop = initialScrollTop;
        }
      }
    });
    ro.observe(containerEl);
    return () => ro.disconnect();
  });

  function handleScroll(e: Event) {
    scrollTop = (e.currentTarget as HTMLDivElement).scrollTop;
  }

  export function getScrollTop(): number {
    return containerEl ? containerEl.scrollTop : scrollTop;
  }

  export function setScrollTop(y: number) {
    if (containerEl) {
      containerEl.scrollTop = y;
      scrollTop = y;
    }
  }

  export function scrollToTop() {
    if (containerEl) {
      containerEl.scrollTop = 0;
      scrollTop = 0;
    }
  }
</script>

<div
  bind:this={containerEl}
  onscroll={handleScroll}
  class="relative h-full min-h-0 w-full overflow-y-auto overflow-x-hidden overscroll-contain pr-1"
>
  <div style="height: {totalHeight}px; position: relative; width: 100%;">
    {#each visibleRows as rowIdx (rowIdx)}
      <div
        style="
          position: absolute;
          top: {rowIdx * rowHeight}px;
          left: 0;
          right: 0;
          height: {rowHeight - gap}px;
          display: grid;
          grid-template-columns: repeat({columns}, minmax(0, 1fr));
          gap: {gap}px;
        "
      >
        {#each Array(columns) as _, colIdx (colIdx)}
          {@const itemIdx = rowIdx * columns + colIdx}
          {#if itemIdx < totalCount}
            {@render card(getItem(itemIdx), itemIdx)}
          {/if}
        {/each}
      </div>
    {/each}
  </div>
</div>
