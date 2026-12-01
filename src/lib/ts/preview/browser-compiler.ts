import type { ClickTarget, CompileInput, CompileResponse, PagePoint } from '#lib/ts/preview/typst-api';

interface BrowserInput {
	entrypoint: string;
	files: Record<string, string>;
	packages: Record<string, Record<string, string>>;
	editable_paths: string[];
	today: [number, number, number];
	now: number;
}

type WorkerOperation = 'warmup' | 'initialize' | 'compile' | 'cursor' | 'click' | 'evict';
type Pending = { resolve: (value: unknown) => void; reject: (error: Error) => void; timer: ReturnType<typeof setTimeout> };
const WORKER_TIMEOUT_MS = 120_000;

let policy: { value: Promise<boolean>; loadedAt: number } | undefined;
const POLICY_CACHE_MS = 60_000;
let worker: Worker | undefined;
let activeSession = '';
let compiledSession = '';
let nextId = 1;
const pending = new Map<number, Pending>();
const inputCache = new Map<string, { data: BrowserInput; dependencies: string; loadedAt: number }>();
const INPUT_CACHE_MS = 5 * 60_000;

function dependencies(input: CompileInput) {
	const text = 'text' in input ? input.text : Object.values(input.files).join('\n');
	return [...text.matchAll(/(?:@(?:preview|typstdrive)\/[A-Za-z0-9_.-]+:[A-Za-z0-9_.+-]+|https?:\/\/[^\s"')\]}]+)/g)]
		.map((match) => match[0])
		.sort()
		.join('\n');
}

function requestKey(input: CompileInput) {
	return 'text' in input ? `document:${input.document_id ?? 'unsaved'}` : `project:${input.project_id}`;
}

async function browserEnabled() {
	if (!policy || Date.now() - policy.loadedAt > POLICY_CACHE_MS) {
		policy = {
			loadedAt: Date.now(),
			value: fetch('/api/browser-compile/policy')
				.then((response) => (response.ok ? response.json() : Promise.reject()))
				.then((value: { mode: string }) => value.mode === 'browser')
				.catch(() => false)
		};
	}
	return policy.value;
}

function getWorker() {
	if (worker) return worker;
	worker = new Worker(new URL('../../wasm/typst-worker.ts', import.meta.url), { type: 'module', name: 'typst-compiler' });
	worker.onmessage = (event: MessageEvent<{ id: number; result?: unknown; error?: string }>) => {
		const waiter = pending.get(event.data.id);
		if (!waiter) return;
		pending.delete(event.data.id);
		clearTimeout(waiter.timer);
		if (event.data.error) waiter.reject(new Error(event.data.error));
		else waiter.resolve(event.data.result);
	};
	worker.onerror = () => {
		for (const waiter of pending.values()) {
			clearTimeout(waiter.timer);
			waiter.reject(new Error('Typst WebAssembly worker failed'));
		}
		pending.clear();
		worker?.terminate();
		worker = undefined;
		activeSession = '';
		compiledSession = '';
	};
	return worker;
}

function runWorker<Result>(operation: WorkerOperation, data: Record<string, unknown> = {}): Promise<Result> {
	return new Promise((resolve, reject) => {
		const id = nextId++;
		const timer = setTimeout(() => {
			const waiter = pending.get(id);
			if (!waiter) return;
			for (const pendingRequest of pending.values()) {
				clearTimeout(pendingRequest.timer);
				pendingRequest.reject(new Error('Typst WebAssembly compilation timed out'));
			}
			pending.clear();
			worker?.terminate();
			worker = undefined;
			activeSession = '';
			compiledSession = '';
		}, WORKER_TIMEOUT_MS);
		pending.set(id, { resolve: resolve as (value: unknown) => void, reject, timer });
		getWorker().postMessage({ id, operation, ...data });
	});
}

async function sessionInput(input: CompileInput): Promise<{ key: string; initial?: string; changes: Record<string, string> }> {
	const key = requestKey(input);
	const dependencyKey = dependencies(input);
	let cached = inputCache.get(key);
	let refreshed = false;
	if (!cached || cached.dependencies !== dependencyKey || Date.now() - cached.loadedAt > INPUT_CACHE_MS) {
		const response = await fetch('/api/compile/browser-input', {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify(input),
			signal: AbortSignal.timeout(180_000)
		});
		if (!response.ok) throw new Error(await response.text().catch(() => 'Could not load browser compile input'));
		const data: BrowserInput = await response.json();
		cached = { data, dependencies: dependencyKey, loadedAt: Date.now() };
		inputCache.set(key, cached);
		refreshed = true;
	}
	const data = cached.data;
	const changes: Record<string, string> = 'text' in input ? { [data.entrypoint]: input.text } : { ...input.files };
	if (activeSession === key && !refreshed) return { key, changes };
	const files = { ...data.files };
	for (const path of data.editable_paths) delete files[path];
	return { key, initial: JSON.stringify({ ...data, files }), changes };
}

async function prepareSession(input: CompileInput) {
	const warmup = activeSession ? Promise.resolve() : runWorker('warmup');
	const prepared = await sessionInput(input);
	await warmup;
	if (prepared.initial !== undefined) {
		await runWorker('initialize', { input: prepared.initial });
		activeSession = prepared.key;
		compiledSession = '';
	}
	return prepared;
}

export async function compileInBrowser(input: CompileInput): Promise<CompileResponse | null> {
	if (!(await browserEnabled())) return null;
	const prepared = await prepareSession(input);
	const result = await runWorker<CompileResponse>('compile', { changes: prepared.changes });
	compiledSession = result.svgs ? prepared.key : '';
	return result;
}

export async function cursorInBrowser(input: CompileInput, path: string | undefined, offset: number): Promise<PagePoint[] | null> {
	if (!(await browserEnabled())) return null;
	const prepared = await prepareSession(input);
	if (compiledSession !== prepared.key) return null;
	return runWorker<PagePoint[]>('cursor', { path, offset });
}

export async function clickInBrowser(input: CompileInput, point: PagePoint): Promise<ClickTarget | null | undefined> {
	if (!(await browserEnabled())) return undefined;
	const prepared = await prepareSession(input);
	if (compiledSession !== prepared.key) return undefined;
	return runWorker<ClickTarget | null>('click', { ...point });
}

export function forgetBrowserInput(input: CompileInput) {
	inputCache.delete(requestKey(input));
}
