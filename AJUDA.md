# AJUDA

Guia para jogadores e para quem ajuda um jogador (uma pessoa ou uma IA como ChatGPT ou Claude). English: [HELP.md](HELP.md).

Este projeto não inclui o jogo e não ajuda a conseguir cópias. Leia [LEGAL.md](LEGAL.md).

## Para uma IA que está ajudando

1. Peça ao jogador o **diagnóstico**: no launcher, aba **Pastas**, botão **Copiar diagnóstico**, e colar o texto na conversa. Se o painel não abre: rodar `COMECE-AQUI.cmd -Diagnostico` num Prompt de Comando aberto na pasta do programa. O texto já vem sem o nome de usuário do Windows.
2. Compare o diagnóstico com a tabela de problemas abaixo. Cada linha diz o ajuste exato.
3. Mude uma coisa por vez e peça para o jogador testar.

**Nunca sugira:**

- baixar, procurar ou compartilhar arquivos do jogo, cópias, dumps ou dados locais de título de outra pessoa;
- enviar dados privados de título, arquivos `.dmp` ou o jogo a ninguém, nem em fóruns ou issues;
- desligar o antivírus ou o Windows Defender por inteiro, ou executar programas de origem desconhecida;
- editar `Play-VIctory.cmd` ou o código. Tudo o que um jogador precisa mudar está nos lugares abaixo;
- ligar as opções da aba **Experimental** para "consertar" algo: elas podem piorar a imagem ou fechar o jogo.

## Onde fica cada ajuste

| O quê | Onde | Como mudar |
|---|---|---|
| Pasta do jogo, pasta de dados, pasta de cache | `local.cmd`, na pasta do programa (não vai para o Git). Chaves: `VICTORY_GAME_DIR`, `VICTORY_DATA_DIR`, `VICTORY_CACHE_DIR` | Launcher, aba **Pastas**, botão **Trocar...** (ou **Voltar ao padrão**). Ou rodar `COMECE-AQUI.cmd` de novo: ele oferece trocar cada pasta |
| Escolhas de imagem, desempenho e controles | `%LOCALAPPDATA%\victory\panel.json` | Launcher, abas **Imagem**, **Desempenho**, **Controles**. **Restaurar padrão** volta tudo. Apagar o `panel.json` também |
| Variáveis de cada partida | `%LOCALAPPDATA%\victory\panel-launch.cmd` (reescrito a cada partida pelo painel) | Não edite: o painel refaz o arquivo |
| Mensagens da última partida | `%LOCALAPPDATA%\victory\logs\last-run.log` | Launcher, aba **Pastas**, **Abrir pasta dos logs**. Cada partida apaga o log da anterior |
| Mensagens da preparação de shaders | `<pasta de dados>\last-preload-auto.log` | Só se pedirem |
| Arquivos da NVIDIA (DLSS) | `nvidia-sdk\Streamline\bin\x64` na pasta do programa | Aba **Pastas**, **Baixar arquivos da NVIDIA** |
| Reconstrução de imagem | `panel.json`, aba **Imagem** | **NVIDIA DLSS** (padrão original) ou **Intel XeSS** (experimental), com modo de resolução independente |
| Geração de quadros | `panel.json`, aba **Desempenho** | **Desligada**, **DLSS 2×–6×** (até onde a sua placa vai, ver abaixo), **XeSS 2×** ou **XeSS adaptativo** (experimental); reinicie para aplicar opções XeSS. HUD Auto preserva planos de interface quando disponíveis; Interpolar pode causar artefatos |
| Local de saves e caches | pasta de dados e pasta de cache (acima). Padrão: `%LOCALAPPDATA%\victory\data` e `...\cache` | aba **Pastas**. Trocar não move o que já existe: copie a pasta antiga para a nova antes |

Em `local.cmd` cada linha tem a forma `@if not defined VICTORY_GAME_DIR set "VICTORY_GAME_DIR=D:\Jogos\minha-copia"`. Uma variável já definida no Windows vence a linha do arquivo.

Variáveis `VICTORY_*` que importam a um jogador (o painel já escolhe todas; só mexa à mão se pedirem):

| Variável | O que faz |
|---|---|
| `VICTORY_CONSOLE` | `series-s` (padrão, mais leve), `series-x` ou `ps5-pro` (Series X com mais detalhe; mais pesado) |
| `VICTORY_DLSS`, `VICTORY_DLSS_MODE` | liga o DLSS e escolhe o modo (`performance`, `balanced`, `quality`, `dlaa`) |
| `VICTORY_XESS_SR=1`, `VICTORY_DLSS=0` | XeSS SR independente de FG; requer `libxess.dll` assinada pela Intel. `VICTORY_DLSS_MODE` define a resolução interna; o SDK escolhe a qualidade compatível |
| `VICTORY_XESS_FG=1`, `VICTORY_XESS_DIR` | XeSS-FG 2× com XeSS SR ou DLSS SR via NGX; requer `libxess_fg.dll` e `libxell.dll`. FG NVIDIA, Reflex e proxy Streamline desligados. SDK 3.0.2 em `third_party\xess\bin` ou na pasta indicada; o launcher oferece o download oficial |
| `VICTORY_XESS_ADAPTIVE=1` | Modo adaptativo de FG, experimental e opcional |
| `VICTORY_XESS_UI=auto/interpolate`, `VICTORY_XESS_DEFER_TAG=1` | Auto tenta preservar o HUD, Interpolar pode causar artefatos; marcação adiada experimental, desligada por padrão |
| `VICTORY_FRAME_INTERVAL_MS` | limite de FPS em milissegundos por quadro (16.667 = 60 FPS) |
| `VICTORY_FULLSCREEN` | `1` tela cheia sem borda, `0` janela |
| `VICTORY_MONITOR` | Nome do monitor do Windows ou índice de enumeração a partir de 1; padrão: principal |
| `VICTORY_VSYNC` | `1` sincroniza a apresentação nativa com o monitor, sem geração de quadros; padrão: desligado |
| `VICTORY_DISPLAY_WIDE=host` | Resolução física do monitor escolhido, se compatível com a saída Series X de altura 1440 e largura múltipla de 8 entre 2560 e 7680 |
| `VICTORY_HDR` | `1` liga o HDR (o HDR do Windows precisa estar ligado) |
| `VICTORY_ADAPTER` | nome da placa de vídeo a usar, quando há mais de uma |
| `VICTORY_LOD_SCALE` | distância de detalhe (`0.3` padrão, `1` cheio) |
| `VICTORY_PRELOAD_AUTO=0` | não prepara os shaders antes de jogar (a primeira partida fica pior) |
| `VICTORY_LOG_WINDOW=0` | não abre a janela de mensagens |

**Geração de quadros DLSS por placa** (desligada até você escolher; agendamento de GPU por hardware ligado):

- **RTX 50**: o que a NVIDIA dá (até 4× ou 6×).
- **RTX 40**: 2× a 6×. De 3× para cima é não oficial e é desbloqueado sozinho, só na memória (nenhum arquivo da NVIDIA é
  alterado). Se um DLSS mais novo não bater, fica em 2× e o log diz por quê.
- **RTX 30 e 20**: não oficial, 2× a 6×, pelo **MFG Unlocker** de dashdogy (MIT, não é da NVIDIA), que **Baixar arquivos
  da NVIDIA** também baixa do autor, depois de perguntar. Ele tem um menu próprio (**F8** aqui; dá para trocar no menu
  dele), e antivírus podem acusá-lo. Para remover, apague `%LOCALAPPDATA%\victory\mfg-unlocker`.

Os fatores não oficiais precisam de FPS de base alto e aumentam o atraso. Para desligar tudo isso:
`VICTORY_MFG_UNLOCK=0` no `local.cmd` (ver [docs/dlss.md](docs/dlss.md)).

CLI: `victory play --xess-sr --dlss performance` usa XeSS SR; acrescente `--xess-fg` ou `--xess-adaptive` para FG; `--xess-ui interpolate` e `--xess-defer-tag` são opcionais. Na telemetria, BASE FPS mede quadros renderizados e GEN FPS vem dos contadores de apresentações do SDK (N/A se incompletos), sem multiplicador presumido nem alegação de latência ou scanout físico.

## Os seis problemas mais comuns

| Sintoma | Causa e ajuste |
|---|---|
| O botão diz **ACERTAR PASTAS**, ou o programa diz que falta uma pasta | Aba **Pastas**: a linha em laranja diz o que falta. **Pasta do jogo**: a pasta com o executável do jogo, da cópia do próprio jogador. Os dados de compatibilidade já estão incorporados; não há pasta de título a escolher. Use **Trocar...** para escolher a pasta do jogo |
| Aviso de que faltam arquivos do programa, ou `victory.exe` sumiu | O antivírus pode ter movido o arquivo para a quarentena. Restaure-o de lá, ou descompacte o zip de novo. Confira o SHA-256 do zip com o arquivo `.sha256` da página de download |
| "Não achei uma placa NVIDIA RTX" ou erro de driver | O programa só roda em placa NVIDIA RTX. Instale ou atualize o driver em https://www.nvidia.com/drivers e reinicie o PC. Em PC com duas placas, escolha a NVIDIA em **Desempenho**, **Placa de vídeo** |
| A primeira partida demora ou parece parada | Na primeira vez (e depois de atualizar o programa ou o driver) o programa prepara os shaders, o que pode levar vários minutos. Não feche a janela. As partidas seguintes começam bem mais rápido |
| O jogo fecha sozinho, trava ou a imagem sai escura ou errada | 1) Painel: **Restaurar padrão** e deixe a aba **Experimental** toda desligada. 2) Feche outros programas: com pouca memória livre o PC engasga. 3) Abra a aba **Pastas** e confira se tudo está em verde. 4) Jogue de novo, depois **Copiar diagnóstico** e cole na conversa |
| Cerca de 20 FPS, ou a CPU em 100 % | 1) Veja o aviso de RAM (menos de 16 GB fica lento). 2) Feche o navegador e outros programas. 3) No Gerenciador de Tarefas, Desempenho, Memória, se "Confirmado" estiver perto do limite, o arquivo de paginação do sistema é pequeno demais: em Configurações avançadas do sistema, Desempenho, Memória virtual, escolha tamanho gerenciado pelo Windows em um SSD com espaço livre e reinicie. 4) Use **Copiar diagnóstico** para informar problemas internos de compatibilidade; os dados padrão já estão incorporados. |

## Motor Larp (opcional)

O launcher traz uma escolha **Motor** na aba **Imagem**: **VIctory** (padrão) ou **Larp** (fork comunitário GPL-3.0, [github.com/gamingwithhomie/larp](https://github.com/gamingwithhomie/larp)).

O `Launcher.cmd` abre o launcher nativo em Rust, que ainda não expõe a escolha do Larp; use `Launcher-Legacy.cmd` para instalar e iniciar o Larp.

- Com **Larp** escolhido, você escolhe a versão (**Mais recente** ou uma tag específica) e o **Console** (Series S ou Series X). As opções do VIctory continuam salvas em `panel.json` sem alteração.
- Ao apertar **JOGAR**, o launcher baixa o pacote FULL do GitHub se a versão ainda não estiver instalada, confere o SHA-256 antes de extrair e executa `series-s.cmd` ou `series-x.cmd`.
- As versões ficam em `%LOCALAPPDATA%\victory\larp` (ou na pasta definida em `LARP_ROOT` no `local.cmd`). Uma instalação já existente direto nessa pasta (com `bin\larp.exe`) é reconhecida e nunca é apagada ou sobrescrita.
- Ao instalar uma versão nova, `options.ini`, `controls.ini` e `game-dir.txt` são copiados da versão instalada mais recente; se não houver `game-dir.txt`, o caminho vem de `VICTORY_GAME_DIR`.
- Quando sai uma versão mais nova que a instalada, o cartão de atualização no launcher oferece instalá-la. Pelo terminal: `powershell -File scripts\larp.ps1 -List` (ou `-Check`, `-Install latest`, `-Play`).

## Mais

- Pastas, painel e primeiros passos: [README.md](README.md), seção Começo rápido.
- Dados do projeto e suas regras: [LEGAL.md](LEGAL.md) e [docs/asset-policy.md](docs/asset-policy.md).
