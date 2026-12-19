/**
 * Extrait le catalogue d'outils de l'amont (snapotter-hq/SnapOtter) vers un
 * JSON versionné dans le dépôt Rust.
 *
 * Usage :
 *   npx tsx tools/extract-registry.ts /chemin/vers/SnapOtter
 *
 * Pourquoi un extracteur plutôt qu'une copie manuelle : le catalogue amont
 * est la source de vérité du routage, des libellés et des limites. On le
 * regénère quand l'amont bouge, et on committe le JSON obtenu pour que la
 * construction Rust n'ait besoin ni de Node ni du dépôt amont.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");

const upstream = process.argv[2] ?? "/tmp/snapotter-upstream/SnapOtter";
if (!upstream) {
  console.error("usage: extract-registry.ts <chemin vers le dépôt SnapOtter>");
  process.exit(2);
}

const shared = `${upstream}/packages/shared/src`;

const constants = await import(`${shared}/constants.ts`);
const section = await import(`${shared}/section.ts`);
const modality = await import(`${shared}/modality.ts`);
// Certains modules n'existent pas dans toutes les versions : on les importe
// si possible, sinon on continue sans leurs donnees.
async function optional(name: string): Promise<Record<string, unknown>> {
  try {
    return (await import(`${shared}/${name}.ts`)) as Record<string, unknown>;
  } catch {
    return {};
  }
}

const examPresets = await optional("exam-presets");
const physicalUnits = await optional("physical-units");
const compression = await optional("compress-presets");
const conversion = await optional("conversion-presets");

const { TOOLS, CATEGORIES, SOCIAL_MEDIA_PRESETS } = constants;
const { SECTIONS, toolSection } = section;
const { MODALITIES } = modality;

const tools = TOOLS.map((tool: Record<string, unknown>) => {
  const sectionId = toolSection(tool as never);
  return {
    id: tool.id,
    name: tool.name,
    description: tool.description,
    category: tool.category,
    icon: tool.icon,
    modality: tool.modality,
    section: sectionId,
    route: tool.route,
    apiPath: `/api/v1/tools/${sectionId}/${tool.id}`,
    acceptedInputs: tool.acceptedInputs,
    outputModality: tool.outputModality ?? null,
    executionHint: tool.executionHint,
    maxInputSizeMB: tool.maxInputSizeMB ?? null,
    shortcut: tool.shortcut ?? null,
    disabled: tool.disabled ?? false,
    experimental: tool.experimental ?? false,
    keywords: tool.keywords ?? [],
  };
});

const out = {
  $generated: "Ne pas éditer à la main : régénérer avec tools/extract-registry.ts",
  upstream: "https://github.com/snapotter-hq/SnapOtter",
  upstreamVersion: constants.APP_VERSION ?? null,
  sections: SECTIONS,
  modalities: MODALITIES,
  categories: CATEGORIES,
  socialMediaPresets: SOCIAL_MEDIA_PRESETS,
  examPresets: examPresets.EXAM_PRESETS ?? examPresets.default ?? null,
  physicalUnits: physicalUnits.PHYSICAL_UNITS ?? null,
  limits: {
    MAX_RESIZE_OUTPUT_DIMENSION: constants.MAX_RESIZE_OUTPUT_DIMENSION,
    MAX_RESIZE_OUTPUT_PIXELS: constants.MAX_RESIZE_OUTPUT_PIXELS,
    MAX_RESIZE_PERCENTAGE: constants.MAX_RESIZE_PERCENTAGE,
    MAX_IMAGE_DPI: constants.MAX_IMAGE_DPI,
    IMAGE_DPI_FORMATS: constants.IMAGE_DPI_FORMATS,
    IMAGE_DPI_PRESETS: constants.IMAGE_DPI_PRESETS,
    MAX_PAGE_SPEC_LENGTH: constants.MAX_PAGE_SPEC_LENGTH,
    MAX_CONTENT_AWARE_RESIZE_PIXELS: constants.MAX_CONTENT_AWARE_RESIZE_PIXELS,
    PDF_MULTI_TOOL_LIMITS: constants.PDF_MULTI_TOOL_LIMITS,
    BASE64_TEXT_MAX_CHARS: constants.BASE64_TEXT_MAX_CHARS,
    CONVERT_CASE_MAX_CHARS: constants.CONVERT_CASE_MAX_CHARS,
    PASSPORT_SPECS: constants.PASSPORT_SPECS,
    PRINT_LAYOUTS: constants.PRINT_LAYOUTS,
    SMART_CROP_FACE_PRESETS: constants.SMART_CROP_FACE_PRESETS,
    BG_REMOVAL_MODELS: constants.BG_REMOVAL_MODELS,
    PYTHON_SIDECAR_TOOLS: constants.PYTHON_SIDECAR_TOOLS,
  },
  compressionPresets: compression.COMPRESS_PRESETS ?? null,
  conversionPresets: conversion.CONVERSION_PRESETS ?? null,
  tools,
};

const target = `${root}/src/tools/registry.json`;
mkdirSync(dirname(target), { recursive: true });
writeFileSync(target, `${JSON.stringify(out, null, 2)}\n`);

const bySection = new Map<string, number>();
for (const t of tools) bySection.set(t.section, (bySection.get(t.section) ?? 0) + 1);
console.log(`registre écrit : ${tools.length} outils`);
for (const [sectionId, count] of bySection) console.log(`  ${sectionId.padEnd(6)} ${count}`);