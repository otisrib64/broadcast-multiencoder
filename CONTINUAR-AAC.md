# CONTINUAR-AAC (perf/aac-encode)

Patch no FFmpeg que a imagem já compila (`docker/ffmpeg/aac-avx2.patch`, LGPL-2.1+ com tabelas MIT), com AVX2 e saída idêntica em bits. O motor não muda.

- Números (mediana, antes → depois, % de um núcleo): encode isolado 1,9x a 2,2x; 32 destinos diferentes AAC 774 → 504, programa 904 → 640; 4 diferentes AAC 151 → 92, programa 202 → 143; 4 iguais AAC 39 → 22, programa 89 → 71.
- Provado: 114 casos com hash igual (128/192/256 kbps, twoloop e fast), 27 casos pela etapa do Dockerfile, com e sem AVX2; `shared_audio_on_air.py` 3 de 3; atraso sem diferença.
- Repetir: `bench/aac_identical.sh`. Bancada em `/tmp/claude-1000/s/171950663783/scratchpad/aac` (some ao reiniciar).
- Falta: construir a imagem de produção inteira e rodar o gate e os testes e2e nela; medir em processador mais novo.
