import { copyFileSync, mkdirSync } from "node:fs";
mkdirSync("dist/ocr", { recursive: true });
for (const lang of ["eng", "jpn", "kor", "chi_sim"]) {
  const file = lang + ".traineddata.gz";
  copyFileSync(
    "node_modules/@tesseract.js-data/" + lang + "/4.0.0_best_int/" + file,
    "dist/ocr/" + file,
  );
}
for (const file of [
  "tesseract.js/dist/worker.min.js",
  "tesseract.js-core/tesseract-core-lstm.wasm.js",
  "tesseract.js/LICENSE.md",
])
  copyFileSync("node_modules/" + file, "dist/ocr/" + file.split("/").pop());
