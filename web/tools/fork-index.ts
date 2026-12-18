import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const [dist, ...names] = process.argv.slice(2);
const index = [];
for (const name of names) {
  const manifest = (await import(pathToFileURL(`${root}plugins/${name}/manifest.ts`).href)).default;
  const bundle = readFileSync(`${dist}/${name}.js`);
  index.push({
    name,
    description: manifest.description,
    ...(manifest.platform ? { platform: manifest.platform } : {}),
    ...(manifest.warning ? { warning: manifest.warning } : {}),
    sha256: createHash('sha256').update(bundle).digest('hex'),
  });
}
writeFileSync(`${dist}/index.json`, JSON.stringify(index, null, 2) + '\n');
writeFileSync(`${dist}/external.json`, JSON.stringify(index, null, 2) + '\n');
