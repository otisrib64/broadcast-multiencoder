// Programs that run on the graphics card. `kernels.ptx` is compiled from this file:
//
//   clang --target=nvptx64-nvidia-cuda -march=sm_50 -O3 -nogpulib -nogpuinc -S kernels.c -o kernels.ptx
//
// The driver turns PTX, which is portable assembly, into code for the card at startup.
// Both produce the same bytes as the GStreamer elements that they replace.

typedef unsigned char u8;
#define GLOBAL __attribute__((address_space(1)))
#define KERNEL __attribute__((device_kernel))

static int clamp(int value, int low, int high) {
  return value < low ? low : value > high ? high : value;
}

static int thread_x(void) {
  return __nvvm_read_ptx_sreg_ctaid_x() * __nvvm_read_ptx_sreg_ntid_x() + __nvvm_read_ptx_sreg_tid_x();
}

static int thread_y(void) {
  return __nvvm_read_ptx_sreg_ctaid_y() * __nvvm_read_ptx_sreg_ntid_y() + __nvvm_read_ptx_sreg_tid_y();
}

// Weights have 6 fraction bits, and each direction rounds to 8 bits, as in `videoscale`.
static int narrow(int sum) { return clamp((sum + 32) >> 6, 0, 255); }

// One plane of `step` interleaved components. Output column x reads `taps_x` input columns from
// `first_x[x]` on with the weights `weight_x[x * taps_x...]`, and rows likewise.
KERNEL void scale(const GLOBAL u8 *in, int in_pitch, GLOBAL u8 *out, int out_pitch, int width, int height, int step,
                  int taps_x, const GLOBAL int *first_x, const GLOBAL int *weight_x,
                  int taps_y, const GLOBAL int *first_y, const GLOBAL int *weight_y, int rows_first) {
  int x = thread_x(), y = thread_y();
  if (x >= width || y >= height) return;
  const GLOBAL u8 *corner = in + (long)first_y[y] * in_pitch + first_x[x] * step;
  weight_x += x * taps_x;
  weight_y += y * taps_y;
  for (int part = 0; part < step; part++) {
    int sum = 0;
    if (rows_first) {
      for (int i = 0; i < taps_x; i++) {
        int column = 0;
        for (int j = 0; j < taps_y; j++) column += weight_y[j] * corner[(long)j * in_pitch + i * step + part];
        sum += weight_x[i] * narrow(column);
      }
    } else {
      for (int j = 0; j < taps_y; j++) {
        int row = 0;
        for (int i = 0; i < taps_x; i++) row += weight_x[i] * corner[(long)j * in_pitch + i * step + part];
        sum += weight_y[j] * narrow(row);
      }
    }
    out[(long)y * out_pitch + x * step + part] = narrow(sum);
  }
}

// Keeps the lines of one field (`parity` 0 is the top one) and averages its neighbors for the
// others, as `deinterlace` does with its default method.
KERNEL void deinterlace(const GLOBAL u8 *in, int in_pitch, GLOBAL u8 *out, int out_pitch, int width, int height,
                        int parity) {
  int x = thread_x(), y = thread_y();
  if (x >= width || y >= height) return;
  int above = y, below = y;
  if ((y & 1) != parity) {
    above = y > 0 ? y - 1 : y + 1;
    below = y < height - 1 ? y + 1 : y - 1;
  }
  out[(long)y * out_pitch + x] = (in[(long)above * in_pitch + x] + in[(long)below * in_pitch + x] + 1) >> 1;
}
