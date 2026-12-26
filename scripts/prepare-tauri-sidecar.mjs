import { cpSync, existsSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';

const profile = process.argv[2] === 'release' ? 'release' : 'debug';
const target = process.argv[3];
const binaryName = process.platform === 'win32' ? 'bifrost.exe' : 'bifrost';
const targetBinaryName = target?.includes('windows') ? 'bifrost.exe' : 'bifrost';
const targetDir = process.env.CARGO_TARGET_DIR || join(process.cwd(), 'target');
const source = target
  ? join(targetDir, target, profile, targetBinaryName)
  : join(targetDir, profile, binaryName);
const destinationDir = join(process.cwd(), 'desktop', 'src-tauri', 'resources', 'bin');
const destination = join(destinationDir, binaryName);

if (!existsSync(source)) {
  console.error(`Missing sidecar binary: ${source}`);
  process.exit(1);
}

mkdirSync(destinationDir, { recursive: true });
cpSync(source, destination);
console.log(`Prepared Tauri sidecar: ${destination}`);
