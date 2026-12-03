import { useEffect, useRef } from "react";

type Layer = {
  contains: (target: Node) => boolean;
  close: () => void;
  escape: boolean;
};

const layers = new Set<Layer>();
let listening = false;
let swallowClick = false;

function onPointerDown(event: PointerEvent) {
  if (layers.size === 0) return;
  const target = event.target;
  if (!(target instanceof Node)) return;
  const miss: Layer[] = [];
  let hit = false;
  for (const layer of layers) {
    if (layer.contains(target)) hit = true;
    else miss.push(layer);
  }
  if (miss.length === 0) return;
  if (!hit) {
    event.preventDefault();
    event.stopPropagation();
    swallowClick = true;
  }
  for (const layer of miss) layer.close();
}

function onClick(event: MouseEvent) {
  if (!swallowClick) return;
  swallowClick = false;
  event.preventDefault();
  event.stopPropagation();
}

function onPointerUp() {
  if (!swallowClick) return;
  queueMicrotask(() => {
    swallowClick = false;
  });
}

function onKey(event: KeyboardEvent) {
  if (event.key !== "Escape" || event.isComposing) return;
  const closers = [...layers].filter((layer) => layer.escape);
  if (closers.length === 0) return;
  event.preventDefault();
  for (const layer of closers) layer.close();
}

function listen() {
  if (listening) return;
  listening = true;
  document.addEventListener("pointerdown", onPointerDown, true);
  document.addEventListener("pointerup", onPointerUp, true);
  document.addEventListener("click", onClick, true);
  document.addEventListener("keydown", onKey);
}

function unlisten() {
  if (!listening || layers.size > 0) return;
  listening = false;
  document.removeEventListener("pointerdown", onPointerDown, true);
  document.removeEventListener("pointerup", onPointerUp, true);
  document.removeEventListener("click", onClick, true);
  document.removeEventListener("keydown", onKey);
}

export function useDismiss(
  active: boolean,
  onClose: () => void,
  contains: (target: Node) => boolean,
  options?: { escape?: boolean },
) {
  const closeRef = useRef(onClose);
  const containsRef = useRef(contains);
  const escape = options?.escape !== false;
  closeRef.current = onClose;
  containsRef.current = contains;

  useEffect(() => {
    if (!active) return;
    const layer: Layer = {
      contains: (target) => containsRef.current(target),
      close: () => closeRef.current(),
      escape,
    };
    layers.add(layer);
    listen();
    return () => {
      layers.delete(layer);
      unlisten();
    };
  }, [active, escape]);
}
