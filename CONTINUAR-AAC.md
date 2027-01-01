# CONTINUAR-AAC (perf/aac-encode)

Ideia: patch no FFmpeg que a imagem já compila (`docker/ffmpeg/aac-avx2.patch`, LGPL-2.1+), com AVX2 e saída idêntica em bits. O motor não muda.

- Bancada: `/tmp/claude-1000/s/171950663783/scratchpad/aac` (`src/` = fonte com um commit por passo, `check.sh`, `ab.sh`, `sum.py`, `eng-base`, `eng-new`). Ela some se a máquina reiniciar; o patch daqui basta para refazer `src/`.
- Repetir a prova: `bench/aac_identical.sh`.
- Estado: passos 1 a 10 prontos; encode isolado perto de 2x, hash igual.
- Falta: conferência completa (todos os sons, sem AVX2), medição oficial 1/4/32, atraso, `shared_audio_on_air.py` 3x, testes da workspace, construir a etapa do Dockerfile.
