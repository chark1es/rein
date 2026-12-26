/** What a local speech model hears: 16 kHz, one channel, 16 bits. */
const SAMPLE_RATE = 16_000;

/** A plain PCM WAV of mono `samples` between -1 and 1. */
export function encodeWav(samples: Float32Array, sampleRate = SAMPLE_RATE): Blob {
  const bytes = new ArrayBuffer(44 + samples.length * 2);
  const view = new DataView(bytes);
  const text = (at: number, value: string) => {
    for (let index = 0; index < value.length; index += 1) {
      view.setUint8(at + index, value.charCodeAt(index));
    }
  };
  text(0, "RIFF");
  view.setUint32(4, 36 + samples.length * 2, true);
  text(8, "WAVEfmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  text(36, "data");
  view.setUint32(40, samples.length * 2, true);
  samples.forEach((sample, index) => {
    const level = Math.max(-1, Math.min(1, sample));
    view.setInt16(44 + index * 2, Math.round(level * 0x7fff), true);
  });
  return new Blob([bytes], { type: "audio/wav" });
}

/** The average of every channel. */
export function mixToMono(channels: readonly Float32Array[]): Float32Array {
  const [first] = channels;
  if (!first || channels.length === 1) return first ?? new Float32Array();
  return first.map((_, index) => {
    let sum = 0;
    for (const channel of channels) sum += channel[index] ?? 0;
    return sum / channels.length;
  });
}

/**
 * Turns a recording into the WAV a local speech model reads. The browser
 * that made it can always decode it, so the computer needs no decoder. Throws
 * when the recording cannot be decoded.
 */
export async function toSpeechWav(recording: Blob): Promise<Blob> {
  // Decoding also resamples to the context's rate.
  const context = new OfflineAudioContext(1, 1, SAMPLE_RATE);
  const audio = await context.decodeAudioData(await recording.arrayBuffer());
  const channels = Array.from({ length: audio.numberOfChannels }, (_, index) =>
    audio.getChannelData(index),
  );
  return encodeWav(mixToMono(channels));
}
