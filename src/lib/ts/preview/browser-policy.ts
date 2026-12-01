export type BrowserCompileMode = 'browser' | 'server';
export interface BrowserCompilePolicy { mode: BrowserCompileMode }

async function request(url: string, method = 'GET', body?: BrowserCompilePolicy): Promise<BrowserCompilePolicy> {
	const response = await fetch(url, {
		method,
		headers: body ? { 'Content-Type': 'application/json' } : undefined,
		body: body ? JSON.stringify(body) : undefined
	});
	if (!response.ok) throw new Error((await response.text().catch(() => '')) || 'Request failed');
	return response.json();
}

export function fetchBrowserCompilePolicy() {
	return request('/api/admin/browser-compile-policy');
}

export function saveBrowserCompilePolicy(policy: BrowserCompilePolicy) {
	return request('/api/admin/browser-compile-policy', 'PUT', policy);
}
