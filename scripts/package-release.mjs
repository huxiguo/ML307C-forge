import { createHash } from "node:crypto";
import {
  closeSync,
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const configPath = join(projectRoot, "src-tauri", "tauri.conf.json");
const config = JSON.parse(readFileSync(configPath, "utf8"));
const version = config.version;
const productSlug = config.productName.replace(/[^a-zA-Z0-9._-]+/g, "-");
const baseName = `${productSlug}-${version}`;
const targetRelease = join(projectRoot, "src-tauri", "target", "release");
const bundleRoot = join(targetRelease, "bundle");
const releaseRoot = join(projectRoot, "release");
const portableRoot = join(releaseRoot, `${baseName}-portable`);
const skipBuild = process.argv.includes("--skip-build");

function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: projectRoot,
    stdio: "inherit",
    ...options,
  });

  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(`${command} 退出码：${result.status ?? result.signal}`);
  }
}

function buildApplication() {
  const pnpmCli = process.env.npm_execpath;

  if (pnpmCli && /\.[cm]?js$/i.test(pnpmCli)) {
    run(process.execPath, [pnpmCli, "tauri", "build"]);
    return;
  }

  const useWindowsShell = process.platform === "win32";
  run(useWindowsShell ? "pnpm.cmd" : "pnpm", ["tauri", "build"], {
    shell: useWindowsShell,
  });
}

function findInstaller(directory, suffix) {
  if (!existsSync(directory)) {
    throw new Error(`找不到安装包目录：${relative(projectRoot, directory)}`);
  }

  const matches = readdirSync(directory).filter(
    (name) => name.toLowerCase().endsWith(suffix) && name.includes(version),
  );
  if (matches.length !== 1) {
    throw new Error(
      `在 ${relative(projectRoot, directory)} 中应恰好找到一个 ${version} 的 ${suffix}，实际为 ${matches.length} 个`,
    );
  }

  return join(directory, matches[0]);
}

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex").toUpperCase();
}

function formatSize(bytes) {
  return `${(bytes / 1024 / 1024).toFixed(2)} MB`;
}

function assertPortableCanBeReplaced() {
  const executable = join(portableRoot, `${productSlug}.exe`);
  if (!existsSync(executable)) {
    return;
  }

  try {
    closeSync(openSync(executable, "r+"));
  } catch (error) {
    if (["EBUSY", "EACCES", "EPERM"].includes(error?.code)) {
      throw new Error(
        `便携版正在运行，无法覆盖 ${relative(projectRoot, executable)}。请先关闭 GB05 Forge（包括任务管理器里的引擎宿主进程），再重新运行 pnpm package:win。`,
      );
    }
    throw error;
  }
}

function packageRelease() {
  const binary = join(targetRelease, "gb05-forge.exe");
  const icon = join(projectRoot, "src-tauri", "icons", "icon.ico");
  const drivers = join(projectRoot, "src-tauri", "resources", "drivers");
  const readme = join(projectRoot, "README.md");

  for (const [path, description] of [
    [binary, "应用主程序"],
    [icon, "应用图标"],
    [drivers, "USB 驱动目录"],
    [readme, "README"],
  ]) {
    if (!existsSync(path)) {
      throw new Error(`缺少${description}：${relative(projectRoot, path)}`);
    }
  }

  const nsisSource = findInstaller(join(bundleRoot, "nsis"), "-setup.exe");
  const msiSource = findInstaller(join(bundleRoot, "msi"), ".msi");
  const nsisOutput = join(releaseRoot, `${baseName}-x64-setup.exe`);
  const msiOutput = join(releaseRoot, `${baseName}_x64_en-US.msi`);
  const portableZip = join(releaseRoot, `${baseName}-x64-portable.zip`);

  // release/ is a generated-artifact directory. Recreate it from scratch only
  // after the build and installer discovery succeeded, so stale installers,
  // checksums, or portable files from an older package can never survive.
  rmSync(releaseRoot, { recursive: true, force: true });
  mkdirSync(releaseRoot, { recursive: true });
  copyFileSync(nsisSource, nsisOutput);
  copyFileSync(msiSource, msiOutput);

  mkdirSync(join(portableRoot, "resources"), { recursive: true });
  copyFileSync(binary, join(portableRoot, `${productSlug}.exe`));
  copyFileSync(readme, join(portableRoot, "README.md"));
  copyFileSync(icon, join(portableRoot, "resources", "icon.ico"));
  cpSync(drivers, join(portableRoot, "resources", "drivers"), {
    recursive: true,
    errorOnExist: true,
    force: false,
  });

  const quotePowerShell = (value) => `'${value.replaceAll("'", "''")}'`;
  run("powershell.exe", [
    "-NoLogo",
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    `$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; Compress-Archive -Path ${quotePowerShell(join(portableRoot, "*"))} -DestinationPath ${quotePowerShell(portableZip)} -CompressionLevel Optimal`,
  ]);

  const assets = [nsisOutput, msiOutput, portableZip];
  const checksumLines = assets.map(
    (path) => `${sha256(path)}  ${relative(releaseRoot, path).replaceAll("\\", "/")}`,
  );
  writeFileSync(join(releaseRoot, `${baseName}-SHA256SUMS.txt`), `${checksumLines.join("\n")}\n`);

  console.log(`\n${productSlug} ${version} 已打包到 ${relative(projectRoot, releaseRoot)}\\：`);
  for (const path of assets) {
    console.log(
      `  ${relative(releaseRoot, path)}  (${formatSize(statSync(path).size)})`,
    );
  }
  console.log(`  ${relative(releaseRoot, portableRoot)}\\  (未压缩的便携版目录)`);
  console.log(`  ${baseName}-SHA256SUMS.txt`);
}

try {
  assertPortableCanBeReplaced();
  if (!skipBuild) {
    buildApplication();
  }
  packageRelease();
} catch (error) {
  console.error(`\n打包失败：${error instanceof Error ? error.message : String(error)}`);
  process.exitCode = 1;
}
