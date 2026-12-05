type Options = Record<string, number | undefined>;
type Draw = (
  context: CanvasRenderingContext2D,
  size: number,
  time: number,
  dark: boolean,
  options: Options,
) => void;
export const MODE_DRAWS: Record<string, Draw>;
export function resolvePreset(
  state: string,
  size: 20,
): { mode: string; speed: number; opts: Options };
