/** Match the server's trimmed Unicode scalar count, including supplementary characters. */
export function scenarioLength(text: string) {
  const length = Array.from(text.trim()).length;
  return { length, valid: length >= 10 && length <= 2000 };
}
