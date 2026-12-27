# Quadra

Cliente BitTorrent em Rust com vários motores (4 ao começar, até 8) que montam juntos um único arquivo.

1. O disco é validado e só o que falta é dividido em partes iguais, uma por motor.
2. Cada motor baixa a sua parte com thread, porta, identidade e conexões próprias. Lotado, troca peers parados por novos.
3. O consolidador confere o SHA-1 de cada peça, grava no arquivo principal, relê e avisa todos.
4. Peça corrompida passa para outro motor, e o peer responsável é banido.
5. Motor que termina ajuda os outros.
6. A cada 12 s testa um motor a mais. Fica se a velocidade subir 8%; senão, é desligado.

## Baixar

[Quadra.exe](https://github.com/joenesbotelho-pixel/quadra/releases/latest/download/Quadra.exe), para Windows 10 ou 11 de 64 bits. Não precisa instalar. Conheça o programa no [site do Quadra](https://joenesbotelho-pixel.github.io/quadra/).

![Quadra durante um download](docs/tela.png)

## Compartilhar

Clique em Arquivo ou Pasta, ao lado de "Compartilhar", ou solte qualquer arquivo ou pasta na
janela. O link magnet é copiado sozinho e o envio já começa, direto dos arquivos originais.
Se só um dos lados aceita conexões de fora, o outro vai até ele, mesmo antes dos metadados.
Se nenhum aceita, é preciso abrir as portas (51413 a 51420, TCP) no roteador de um deles.
O link funciona enquanto o Quadra estiver aberto (ou alguém que já baixou tudo continuar enviando).
Se os arquivos mudarem, o envio para com um aviso: compartilhe de novo para gerar outro link.

## Usar e compilar

    cargo run --release              # abre o programa
    cargo test                       # testes, com downloads locais reais
    cargo run --example baixar -- <torrent ou magnet> <pasta> [segundos]

Precisa do Rust e do Visual Studio Build Tools com o Windows SDK. O ícone sai de
`assets/gerar_icone.py`. Enviar uma tag `v*` compila e publica a versão no GitHub.

## Código

| Arquivo | Função |
| --- | --- |
| `src/create.rs` | transforma um arquivo ou pasta em torrent |
| `src/swarm.rs` | divide as peças e decide quem baixa cada bloco |
| `src/scaler.rs` | decide quantos motores a banda livre comporta |
| `src/torrent.rs` | os motores, o consolidador, trackers e DHT |
| `src/peer.rs`, `src/wire.rs` | conexão e protocolo com outros clientes |
| `src/storage.rs` | escrita e leitura do arquivo principal |
| `src/session.rs` | portas, lista de torrents e estado salvo |
| `src/ui/` | interface (egui) |

## Ainda não tem

uTP, criptografia de protocolo, abertura automática de portas (UPnP), torrents só v2.

## Créditos

Criado por [joenesbotelho-pixel](https://github.com/joenesbotelho-pixel).

Feito em Rust com [egui](https://github.com/emilk/egui) (interface), [Tokio](https://tokio.rs) (rede),
[mainline](https://github.com/pubky/mainline) (DHT) e [reqwest](https://github.com/seanmonstar/reqwest) (trackers HTTP).
