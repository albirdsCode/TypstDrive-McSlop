import init, {
	compile_session,
	evict_cache,
	initialize_session,
	session_click_target,
	session_cursor_positions
} from './generated/typstdrive_wasm.js';

type RequestMessage = {
	id: number;
	operation: 'warmup' | 'initialize' | 'compile' | 'cursor' | 'click' | 'evict';
	input?: string;
	changes?: Record<string, string>;
	path?: string;
	offset?: number;
	page?: number;
	x?: number;
	y?: number;
};

let initialized: Promise<unknown> | undefined;

function initialize() {
	initialized ??= init();
	return initialized;
}

self.onmessage = async (event: MessageEvent<RequestMessage>) => {
	const request = event.data;
	try {
		await initialize();
		let result: unknown;
		switch (request.operation) {
			case 'warmup':
				result = null;
				break;
			case 'initialize':
				initialize_session(request.input ?? '');
				result = null;
				break;
			case 'compile':
				result = JSON.parse(compile_session(JSON.stringify(request.changes ?? {})));
				break;
			case 'cursor':
				result = JSON.parse(session_cursor_positions(request.path ?? '', request.offset ?? 0));
				break;
			case 'click':
				result = JSON.parse(session_click_target(request.page ?? 1, request.x ?? 0, request.y ?? 0));
				break;
			case 'evict':
				evict_cache();
				result = null;
				break;
		}
		self.postMessage({ id: request.id, result });
	} catch (error) {
		self.postMessage({ id: request.id, error: error instanceof Error ? error.message : String(error) });
	}
};
