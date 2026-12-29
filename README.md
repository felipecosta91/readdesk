<div align="center">

<img src="assets/icon-256.png" width="120" alt="Ícone do Redesk">

# Redesk

**Veja e controle os computadores da sua rede local.**<br>
Sem conta, sem servidor e sem código de pareamento.

[![Executáveis](https://github.com/felipecosta91/readdesk/actions/workflows/build.yml/badge.svg)](https://github.com/felipecosta91/readdesk/actions/workflows/build.yml)
![Windows | macOS | Linux](https://img.shields.io/badge/Windows%20%7C%20macOS%20%7C%20Linux-c8102e)
[![Licença MIT](https://img.shields.io/badge/licen%C3%A7a-MIT-555)](LICENSE)

[Instalar](#instalar) · [Usar](#usar) · [Segurança](#segurança) · [Limitações](#limitações) · [Compilar](#compilar)

<img src="docs/tela-inicial.png" width="640" alt="Lista de aparelhos encontrados na rede, com o botão Acessar">

</div>

## Recursos

| | |
| --- | --- |
| **Descoberta automática** | Varre a faixa de IPs da rede e lista quem está com o Redesk aberto. |
| **Acesso direto** | Um clique em **Acessar** e a tela aparece. Ninguém precisa aceitar do outro lado. |
| **Copiar e colar** | Texto, arquivos e pastas, nos dois sentidos, durante a sessão. |
| **Tela cheia** | A imagem se ajusta a qualquer resolução sem deformar. |
| **Seu teclado é o que vale** | `ç`, `ã` e `€` chegam certos, seja qual for o layout do outro lado. |
| **Atalhos entre sistemas** | De um Mac para Windows ou Linux, `Cmd+C` vira `Ctrl+C`, e vice-versa. |

## Instalar

Baixe o arquivo do seu sistema em [Releases](https://github.com/felipecosta91/readdesk/releases) e instale nos dois computadores.

| Sistema | Arquivo |
| --- | --- |
| Windows 10 e 11 | `Redesk-…-windows-x64-instalador.exe` |
| macOS 12.3 ou mais novo | `Redesk-…-macos.dmg` |
| Debian 12+, Ubuntu 24.04+ | `redesk-…-linux-x64.deb` |
| Fedora e similares | `redesk-…-linux-x64.rpm` |

Para Linux ARM, use os arquivos `linux-arm64`. Há também uma versão portátil para Windows e um `.tar.gz` para Linux.

Os executáveis não são assinados, então o sistema avisa na primeira abertura.

<details>
<summary><b>Windows</b></summary>

Na tela do SmartScreen, clique em **Mais informações** e depois em **Executar assim mesmo**.

</details>

<details>
<summary><b>macOS</b></summary>

1. Arraste o Redesk para **Aplicativos** e tente abrir.
2. Vá em **Ajustes do Sistema → Privacidade e Segurança** e clique em **Abrir Mesmo Assim**.
3. No Redesk, use os botões para permitir **Gravação de Tela** e **Acessibilidade**, e abra o aplicativo de novo.

O macOS pode pedir essas permissões outra vez após uma atualização.

</details>

<details>
<summary><b>Linux com firewall</b></summary>

Libere a porta 47110 em TCP e UDP para a sua rede:

```bash
sudo ufw allow from 192.168.0.0/16 to any port 47110
```

</details>

## Usar

1. Abra o Redesk nos dois computadores, na mesma rede.
2. Espere o outro aparelho aparecer na lista e clique em **Acessar**.
3. Use **F11** para entrar e sair da tela cheia. **Esticar** preenche a tela toda.

Fechar a janela principal só minimiza o Redesk. Para encerrar e bloquear o acesso, use **Sair**.

## Segurança

> [!WARNING]
> Por padrão, qualquer pessoa na mesma rede pode ver e controlar o computador, sem senha. Em redes de hotel, café ou empresa, defina uma senha em **Ajustes**.

- Em **Ajustes** também dá para permitir só a visualização ou desativar o acesso.
- Conexões de fora da rede local são recusadas.
- O tráfego da sessão é criptografado (Noise XX, ChaCha20-Poly1305).
- Quem está no computador recebe uma notificação a cada acesso e pode desconectar a sessão.
- Durante a sessão, tudo que for copiado em um lado vai para o outro, inclusive senhas.

## Limitações

- **Internet:** só funciona na rede local. Para acesso externo, use uma VPN que entregue IPs de rede privada.
- **Windows:** não controla a tela de login, o Ctrl+Alt+Del nem janelas de administrador.
- **Linux:** prefira a sessão X11. No Wayland, o sistema pede autorização e o suporte varia com o ambiente gráfico.
- **Redes de visitantes:** costumam isolar os aparelhos, que então não se enxergam.
- **Arquivos:** até 4 GB por cópia (`max_copy_mb` em `config.json`). As cópias recebidas são apagadas após 24 horas.

## Compilar

Requer [Rust](https://rustup.rs). No Linux, as dependências estão em [build.yml](.github/workflows/build.yml).

```bash
cargo run --release
```

Cada envio para a `main` gera os executáveis na aba **Actions**. Para publicar uma versão, atualize `version` no `Cargo.toml` e envie uma tag, ou crie a release pela página do GitHub. Os instaladores são anexados quando a action termina, em cerca de 10 minutos.

```bash
git tag v0.1.0 && git push origin v0.1.0
```

## Licença

[MIT](LICENSE)
