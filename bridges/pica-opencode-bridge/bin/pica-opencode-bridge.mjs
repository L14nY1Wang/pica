#!/usr/bin/env node
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { runStdioBridge } from '../src/bridge.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const bridgeRootDir = path.resolve(__dirname, '..');

await runStdioBridge(process.argv.slice(2), { bridgeRootDir });
