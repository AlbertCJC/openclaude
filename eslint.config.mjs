import { dirname } from "path";
import { fileURLToPath } from "url";
import { FlatCompat } from "@eslint/eslintrc";

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const compat = new FlatCompat({
  baseDirectory: __dirname,
});

const eslintConfig = [
  ...compat.extends("next/core-web-vitals", "next/typescript"),
  {
    ignores: [
      "node_modules/**",
      ".next/**",
      "out/**",
      "build/**",
      "release/**",
      "dist-desktop/**",
      "data/**",
      "rust/target/**",
      "next-env.d.ts",
    ],
  },
  {
    // CommonJS on purpose: the npx launcher, the desktop auth shim, and scripts inside bundled skills.
    files: ["desktop/**/*.js", "bin/**/*.js", "skills/**/*.js"],
    rules: { "@typescript-eslint/no-require-imports": "off" },
  },
];

export default eslintConfig;
