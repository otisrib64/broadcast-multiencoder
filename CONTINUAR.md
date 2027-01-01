# CONTINUAR (perf/input-path)
Bancada: /tmp/claude-1000/s/171950663783/scratchpad/entrada (medir.py, pix.sh, atraso.py, suite.sh), sempre com flock medicao.lock.
Feito: m1 seletor sem cópia; m2 quadro fica na GPU; m3 decoder usa pool/stream do encoder; m4 escala na GPU; m5 desentrelaça na GPU.
Números (1 rodada, caminho da imagem em % de núcleo): 1080p 23,9 -> 3,1; 720p 57,0 -> 3,6; 1080i 29,3 -> 2,7.
Provado: bytes iguais (testes em card/) e 0 quadros diferentes na entrada do encoder em 4 casos.
Corrigido (m6): a m3 deixava um encoder lotado segurar o decoder (visto com 5 programas); agora filas separadas e espera na placa.
Falta: repetir com m6: medição final, suíte e2e, pixels, 4 programas; conferência da workspace.
