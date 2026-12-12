import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

const manifestPath = path.join(
  rootDir,
  "src-tauri",
  "gen",
  "android",
  "app",
  "src",
  "main",
  "AndroidManifest.xml"
);
const gradlePath = path.join(
  rootDir,
  "src-tauri",
  "gen",
  "android",
  "app",
  "build.gradle.kts"
);

const REQUIRED_PERMISSIONS = [
  "android.permission.INTERNET",
  "android.permission.ACCESS_NETWORK_STATE",
  "android.permission.ACCESS_WIFI_STATE",
  "android.permission.CHANGE_WIFI_MULTICAST_STATE",
  "android.permission.WAKE_LOCK",
];

if (!fs.existsSync(manifestPath)) {
  console.error(`AndroidManifest.xml not found at ${manifestPath}. Run 'npx tauri android init' first.`);
  process.exit(1);
}

let manifest = fs.readFileSync(manifestPath, "utf8");

for (const perm of REQUIRED_PERMISSIONS) {
  if (!manifest.includes(perm)) {
    manifest = manifest.replace(
      /(<manifest[^>]*>)/,
      `$1\n    <uses-permission android:name="${perm}" />`
    );
  }
}

if (manifest.includes("android:usesCleartextTraffic")) {
  manifest = manifest.replace(
    /android:usesCleartextTraffic="[^"]*"/,
    'android:usesCleartextTraffic="true"'
  );
} else {
  manifest = manifest.replace(
    "<application",
    '<application\n        android:usesCleartextTraffic="true"'
  );
}

fs.writeFileSync(manifestPath, manifest, "utf8");
console.log("Updated AndroidManifest.xml with local Wi-Fi, multicast, wake lock, and cleartext HTTP permissions.");

if (fs.existsSync(gradlePath)) {
  let gradle = fs.readFileSync(gradlePath, "utf8");
  gradle = gradle.replace(
    'manifestPlaceholders["usesCleartextTraffic"] = "false"',
    'manifestPlaceholders["usesCleartextTraffic"] = "true"'
  );
  fs.writeFileSync(gradlePath, gradle, "utf8");
  console.log("Updated app/build.gradle.kts to enable cleartext HTTP on local LAN/hotspot transfers.");
}
