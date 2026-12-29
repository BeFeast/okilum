// Run with cwd at the exact upstream release source, using its Effect dependency.
import { pathToFileURL } from 'node:url';
import { resolve } from 'node:path';
import { writeFile } from 'node:fs/promises';
const root = resolve(process.argv[2]);
const load = (path) => import(pathToFileURL(resolve(root, path)).href);
const Schema = await load('node_modules/effect/dist/Schema.js');
const orchestration = await load('packages/contracts/src/orchestrationV2.ts');
const { WsRpcGroup } = await load('packages/contracts/src/rpc.ts');
const { EnvironmentHttpApi } = await load('packages/contracts/src/environmentHttp.ts');
const environment = await load('packages/contracts/src/environment.ts');
const auth = await load('packages/contracts/src/auth.ts');
const schemas = {};
// Match the registered tags, not just exported DTO names. test_manager_gate.py
// compares these tags with the native client call sites.
const managerMethods = [
  'orchestration.subscribeShell', 'orchestration.subscribeThread',
  'orchestration.dispatchCommand', 'orchestration.getTurnItem',
  'server.getConfig', 'attachments.createUploadUrl', 'attachments.delete',
  'assets.createUrl',
];
for (const method of managerMethods) {
  if (WsRpcGroup.requests.has(method)) schemas[`${method}.registered`] = Schema.Literal(method);
}
for (const method of ['subscribeShell', 'subscribeThread', 'dispatchCommand', 'getTurnItem']) {
  for (const direction of ['input', 'output']) {
    const schema = orchestration.OrchestrationV2RpcSchemas[method]?.[direction];
    if (schema) schemas[`${method}.${direction}`] = schema;
  }
}
// These calls omit resumeFrom and compactIds. Export the full shell snapshot
// and the decoded history page (the wire codec can also encode compact IDs).
const managerRoutes = [
  ['shellSnapshot', '/api/orchestration/shell'],
  ['threadHistoryPage', '/api/orchestration/threads/{id}/history'],
];
for (const [name, path] of managerRoutes) {
  const endpoint = EnvironmentHttpApi.groups.orchestration?.endpoints[name];
  if (endpoint?.method !== 'GET' || endpoint.path.replace(/:[^/]+/g, '{id}') !== path) continue;
  const key = `GET ${path}`;
  schemas[`${key}.registered`] = Schema.Literal(key);
  const outputs = [...endpoint.success].map(Schema.toType).filter((schema) => {
    // The resumable reply is only used with a resumeFrom query parameter.
    return name !== 'shellSnapshot' ||
      Schema.toJsonSchemaDocument(schema).schema.properties?.resumable?.enum?.[0] !== true;
  });
  if (outputs.length === 1) schemas[`${key}.output.decoded`] = outputs[0];
}
// ID-table codecs deliberately expose ParsedJson/Unknown on the encoded side.
// Export their real decoded contracts explicitly; these are consumer-shape
// expectations, not evidence of wire compatibility (the native probe proves it).
for (const method of ['attachments.createUploadUrl', 'attachments.delete', 'assets.createUrl']) {
  const rpc = WsRpcGroup.requests.get(method);
  if (!rpc) continue;
  schemas[`${method}.input`] = rpc.payloadSchema;
  if (method !== 'attachments.delete') schemas[`${method}.output`] = rpc.successSchema;
}
const decodedRoots = [
  'OrchestrationV2ShellStreamItem',
  'OrchestrationV2ThreadStreamItem',
  'OrchestrationV2ThreadBoundedSnapshot',
];
for (const name of decodedRoots) {
  if (!orchestration[name]?.ast) throw new Error(`Missing upstream schema: ${name}`);
  schemas[`${name}.decoded`] = Schema.toType(orchestration[name]);
}
schemas.ExecutionEnvironmentCapabilities = environment.ExecutionEnvironmentCapabilities;
schemas.ServerAuthDescriptor = auth.ServerAuthDescriptor;
schemas.AuthTokenExchangeRequest = auth.AuthTokenExchangeRequest;
schemas.AuthAccessTokenResult = auth.AuthAccessTokenResult;
function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  if (value && typeof value === 'object') return Object.fromEntries(
    Object.keys(value).sort().map(key => [key, sorted(value[key])]));
  return value;
}
const output = {};
for (const [name, schema] of Object.entries(schemas)) {
  if (!schema?.ast) throw new Error(`Missing upstream schema: ${name}`);
  output[name] = Schema.toJsonSchemaDocument(schema);
  if (name.endsWith('.decoded') && (
    !output[name]?.schema || Object.keys(output[name].schema).length === 0
  )) throw new Error(`Opaque decoded consumer schema: ${name}`);
}
await writeFile(process.argv[3], JSON.stringify(sorted(output), null, 2) + '\n');
