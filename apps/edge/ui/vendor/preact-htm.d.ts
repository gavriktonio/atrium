// Types for preact-htm.js: htm 3.1.1's `htm/preact/standalone` build
// (Preact 10 with hooks, and htm). Only what the dashboard uses, loosely.

export type VNode = { type: unknown; props: Record<string, unknown>; key: unknown };
export type Child = VNode | string | number | boolean | null | undefined | Child[];

export function html(strings: TemplateStringsArray, ...values: unknown[]): VNode;
export function render(tree: VNode, parent: Element): void;
export function useState<T>(initial: T | (() => T)): [T, (next: T | ((prev: T) => T)) => void];
export function useEffect(effect: () => void | (() => void), deps?: unknown[]): void;
export function useLayoutEffect(effect: () => void | (() => void), deps?: unknown[]): void;
export function useMemo<T>(factory: () => T, deps: unknown[]): T;
export function useCallback<T extends (...args: never[]) => unknown>(fn: T, deps: unknown[]): T;
export function useRef<T>(initial: T): { current: T };
