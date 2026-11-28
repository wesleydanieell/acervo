# Arquitetura evolutiva

## Base atual
Tauri 2 / Rust, React 19 / TypeScript. App.tsx coordena navegação; CatalogCenter, SourcesCenter, DownloadsCenter separam áreas. Rust já possui catalog_lists, organization, sources, source_search, downloads, download_validation e covers. SQLite legado para consultas, listas JSON/CSV, integração Noctalia. Manter contratos existentes.

## Direção
- Modelo conceitual: obra -> edição -> arquivo físico; coleção virtual e raiz física independentes. Não é uma migração aprovada.
- Rust é autoridade para caminhos, validação, persistência e operações físicas. UI não decide segurança de caminhos.
- Evoluir fontes declarativas por manifesto versionado e capacidades; sem execução arbitrária no host.
- Transferir para staging, validar, resolver destino, confirmar conforme política, efetivar sem sobrescrita e atualizar associação. Separar estado de transferência de importação.
- Regras de organização com prévia, colisões, links simbólicos, falhas parciais e recuperação.
- Separar componentes UI e testar lógica pura; preservar tema e acessibilidade.

## Associação de arquivos (incremento)

Fichas JSON podem associar arquivos físicos existentes por seleção e confirmação explícita. Rust valida o ID e os campos de identidade, arquivo dentro da raiz, conflitos com fichas JSON e referências legadas. A pasta planejada permanece intacta e o arquivo não é movido; gravação atômica com backup. O ID negativo atual depende da posição da ficha, portanto a comparação de identidade é obrigatória. Próximo passo: identidade estável persistente e vínculo de download à raiz/ficha de origem, com recuperação caso a gravação da associação falhe depois do download. SQLite legado não é alterado por este comando.


## Referência de aquisição persistente

A fila registra a raiz e a identidade exata da ficha JSON. A identidade é revalidada durante a associação e tolera reordenação da lista, mas não edição dos campos identificadores. As operações de escrita do catálogo JSON são serializadas no processo. O salvamento físico e a associação têm resultados distintos; falha de metadados não apaga o livro importado. UUIDs persistentes e recuperação transacional entre arquivo, ficha e histórico continuam no roadmap.

## Host de extensões

Consulte [Acervo Extension API e Host v1](extension-api.md). Os adaptadores implementam o contrato comum; catálogo, downloads e segurança de rede são serviços do aplicativo.


## Planejamento estrutural da biblioteca

O contrato de prévia em `library_restructure.rs` recebe operações tipadas e valida o inventário de subárvores. `library_reference_impact.rs` calcula o impacto de prefixos relativos em catálogo SQLite, listas JSON, índices manuais e edições. Não há comando de aplicação estrutural. O mapa é simultâneo, sem cascata e sem substituição textual parcial. A UI e a IA devem consumir o mesmo contrato, sem replicar validação no frontend.

O caminho planejado de uma obra é independente de suas associações físicas. Identidades de aquisição incluem o destino planejado, por isso o executor não pode modificar apenas as fichas. A política inicial de prévia está em `downloads/restructure.rs`; diferencia registros históricos de destinos atuais, bloqueia importações pendentes e evita adivinhar raízes de downloads sem ficha. Regras permanecem em localStorage por raiz e sua prévia tipada depende de snapshot fornecido pelo frontend. A chamada estrutural usa spawn_blocking para não bloquear a thread da UI. O próximo incremento deve definir snapshots exatos, coordenação da fila e regras, identidade física e recuperação durável; cache é derivado e deve ser invalidado/reconciliado, não tratado como identidade primária. Consulte [especificação](../product/library-workspace.md) e [registro de continuidade](../development/handoff.md).


### Revisão física da proposta estrutural

`library_restructure/snapshot.rs` observa metadados da raiz, ancestrais de origens/destinos, entradas do inventário e caminhos ausentes, em mapa ordenado. O SHA-256 inclui versão do formato, raiz canônica, operações em ordem e observações; é uma revisão física e não um hash de conteúdo, token de aprovação ou reserva de mutação. Observações repetidas divergentes retornam erro; diretórios são observados antes e depois da leitura. A chamada de prévia aceita `expectedFilesystemRevision` opcional e rejeita revisão divergente. Em Unix a revisão inclui dev/inode/ctime; outras plataformas usam tamanho e timestamps disponíveis (menor garantia). A futura execução precisa de proteção contra TOCTOU, validação de identidades persistidas, snapshots do catálogo/fila/regras e coordenação de mutações; a revisão não autoriza escrita.


### Revisão lógica e composta

A análise de referências reutiliza a leitura das fichas JSON para projetar a UI e calcular a revisão, sem reler o arquivo para o hash. A revisão lógica inclui os campos existentes do modelo SQLite (ordenados por ID), fichas JSON interpretadas e índices tipados completos. Não equivale a um snapshot exato de armazenamento para rollback. A fila usa uma projeção ordenada por ID dos registros pertinentes à raiz ou não vinculados, exclui progresso volátil e histórico salvo, e preserva o estado/intenções de importação na revisão. A revisão composta vincula essas informações, as regras completas fornecidas, os impactos e a revisão física; `expectedPlanRevision` permite revalidação somente leitura.

Referências físicas afetadas são verificadas sem seguir links simbólicos; registros manuais têm sua identidade comparada com a observada. Referências órfãs/identidades divergentes aparecem como bloqueios diagnósticos. Fingerprints de edições, coordenação global, snapshot consistente entre módulos, comparação imediatamente antes de escrever e journal exato permanecem requisitos do futuro executor.


### Coordenação de mutações por biblioteca

`library_mutations::Reservation` registra a raiz canônica em memória; raízes iguais ou ancestral/descendente conflitam, raízes independentes podem obter reservas simultâneas. A aquisição é não bloqueante quanto a operações em andamento: retorna erro de biblioteca ocupada. RAII libera ao sair, inclusive em erro. A ordem é reserva da biblioteca → locks internos dos módulos (manual, listas, edições ou fila conforme operação). O mutex do registro de reservas não permanece adquirido durante I/O nem durante a operação. Movimentos em lote e suas reversões recebem a mesma reserva por referência, sem aquisição recursiva. A reserva cobre criação de pasta, movimento simples/lote, organização JSON/inteligente, edição manual, importação de listas, associação explícita de catálogo, importação/recovery de downloads e prévia estrutural. Os helpers internos de associação e edição chamados pela importação continuam usando seus locks locais; os chamadores externos devem adquirir a reserva antes.

Limites: a coordenação é somente no processo, não controla mudanças externas, outros processos, aliases físicos não resolvidos por canonicalize (ex.: bind mounts), cache derivado ou mudanças da fila que não importam arquivos. Locks globais existentes podem serializar partes de operações em raízes independentes. Regras ainda estão em localStorage. Não há reserva durável, transação distribuída, journal ou executor estrutural. Importação automática concorrente permanece pronta e é suspensa com mensagem para ação manual. Não alterar a ordem de aquisição nem chamar comandos que adquirem reserva de dentro de uma operação reservada.


### Integridade de edições e destinos futuros

A verificação de edições reaproveita `library_editions::verify_book`, limitando a leitura ao tamanho esperado (mais um byte para detectar crescimento) e validando metadados durante o hash. O planejador reserva no máximo 1 GiB e 512 tentativas de verificação de edições afetadas por proposta, em ordem de caminho; excedentes são bloqueios diagnósticos `editionVerificationDeferred`. O contador checked representa tentativas, não sucessos; arquivos ausentes são tratados separadamente. A verificação manual tem seu próprio custo, não incluído nesse orçamento. Não substitui revalidação antes da escrita nem resolve condições de corrida externas.

`downloadImpact.destinationConflicts` agrupa destinos prospectivos por caminho completo, considerando destino planejado e da ficha, e reporta convergências novas de origens distintas com IDs distintos da mesma raiz. Históricos, outras raízes e intenções de importação existentes são excluídos (intenções têm diagnóstico próprio); avulsos não recebem raiz presumida. Igualdade é textual por caminho canônico relativo; colisões com arquivos físicos após aplicação e equivalência de nomes case-insensitive permanecem pendentes.


### Journal estrutural: primeiro incremento

`library_journal.rs` implementa intenção e log append-only por biblioteca no diretório de serviço protegido. Cada registro imutável tem versão, número sequencial, checksum anterior, evento e checksum SHA-256; leitura limitada a 128 etapas, 516 registros publicados, 256 KiB por registro e 1032 entradas totais. A criação/publicação usa arquivo temporário exclusivo, sync_all, rename sem substituição e sincronização de diretório. Falhas de sincronização não autorizam iniciar a próxima etapa. O leitor rejeita lacunas, registros inválidos, transições ilegais e diretório vazio; arquivos temporários regulares de publicação interrompida não são considerados checkpoints.

Estados: Applying(completed,inFlight), RollingBack(remaining,inFlight), Committed, RolledBack. Prepared antecede qualquer escrita estrutural; BeginStep e BeginCompensation antecedem a respectiva ação; StepApplied/StepCompensated confirmam o resultado. StepNotApplied/CompensationNotApplied exigirão evidência física/persistida de não aplicação no executor futuro. Não há autorização para executar ou compensar um inFlight ambíguo apenas por conhecer seu índice. Compensações ocorrem em ordem inversa. Estados terminais não aceitam eventos adicionais.

O comando inspect_library_journal apenas consulta o estado, sem criar arquivos. O coordenador consulta o journal após reservar a raiz, sem manter o mutex global de reservas; pendência ou erro de leitura rejeita a operação. A inspeção independente pode observar uma criação em andamento e responder erro transitório. O bloqueio persistido é por raiz consultada; ainda não descobre journals pendentes em raízes ancestrais/descendentes após reinício. Não há bypass de recuperação disponível. O writer interno não é chamado por comandos produtivos; em plataformas sem sincronização de diretórios implementada, falha antes de criar. O encadeamento detecta corrupção e lacunas, mas não é autenticação contra quem pode reescrever o journal nem prova contra remoção de um sufixo inteiro. Ainda não há snapshots exatos, identidade forte de origem na intenção, arquivamento/rotação, execução, recuperação automática ou undo/redo.


### Imagens de recuperação e identidade de origem

`library_journal/images.rs` define imagens ausentes ou bytes exatos com tamanho/hash SHA-256. Blobs deduplicados são publicados sem sobrescrita antes da intenção (16 MiB por blob, 64 MiB total). Reabertura valida o conjunto exato de blobs, hashes e tamanhos; journal incompleto ou corrompido continua bloqueando a reserva. O snapshot preserva bytes, não apenas campos interpretados, e distingue ausência de arquivo vazio. A preparação compara a imagem anterior dos recursos JSON locais (listas, metadados manuais e edições) com o conteúdo atual. Não há restauração nem adaptadores SQLite/queue/rules; uma cópia ingênua de banco SQLite em uso não serve como snapshot transacional.

Passos MoveFolder passam a exigir FolderIdentity, com dev/inode e nascimento opcional em Unix, verificada na preparação. Não prova integridade da subárvore nem exclui reutilização de inode; criação de pasta precisa de evidência própria. Outros sistemas sem implementação falham fechados. O formato ainda é experimental e não lê intenções da versão anterior com descritores textuais; nenhum writer produtivo foi habilitado. Verificação de blobs na reabertura tem custo limitado, mas ainda não otimizado. O executor e os adaptadores de recuperação devem verificar o estado antes de cada escrita e compensação, inclusive concorrência externa.


### Inspeção de recuperação

`RecoveryReservation` compartilha o registro de exclusão em memória com Reservation, mas é um tipo distinto, sem acesso aos helpers de escrita que exigem Reservation. Exige journal válido e pendente. `inspect_library_recovery` usa essa capacidade exclusivamente para diagnosticar a etapa inFlight; não altera o journal nem os recursos. Before e After indicam o estado original/proposto independentemente da direção de aplicação ou compensação. JSON local é comparado por imagem exata; movimentação exige origem/destino mutuamente exclusivos, pais existentes e identidade dev/inode/nascimento. Sem nascimento retorna Unsupported; isso não prova integridade dos descendentes. CreateFolder existente é conflito sem identidade comprovada. SQLite, fila e regras ainda retornam Unsupported. Erros de leitura falham fechados. Nenhuma classificação autoriza automaticamente um checkpoint, compensação ou restauração. Persistem os limites da coordenação entre processos e raízes sobrepostas após reinício.


### Adaptador transacional do catálogo SQLite

`library_journal/sqlite.rs` usa snapshots lógicos canônicos de todas as linhas do modelo de referência, ordenadas por ID, com hash do schema e identidade lógica título/autor. Preserva NULL, strings vazias e JSON textual original; no remapeamento só serializa novamente arrays alterados. Captura sob transação read-only, inclusive WAL; não faz cópia de arquivo DB. Orçamento 50 mil linhas e 16 MiB serializados. O adaptador interno replace adquire transação IMMEDIATE, exige estado anterior exato (ou estado desejado para idempotência), atualiza apenas as duas colunas de referência e confirma pós-condição antes de commit. Conflitos ou constraints abortam integralmente. Rejeita triggers em livros e FKs de outras tabelas apontando para livros; não cobre todo schema arbitrário, colunas geradas ou identidade física do banco. Demais colunas não são restauradas nem substituídas. A classificação do journal usa a mesma captura; nenhum IPC chama replace. Ainda é necessário vincular adaptadores ao executor e validar cada fronteira de durabilidade e concorrência externa.


### Adaptador de referências JSON

`library_journal/json.rs` usa imagens de bytes exatos de recursos existentes, com decodificadores validados compartilhados. Listas preservam envelope/campos desconhecidos e valores não afetados; índices usam modelos tipados, remapeiam chaves e caminho de edição, mantêm identidades/fingerprints e incrementam revisão manual na proposta. Colisões/ambiguidade falham fechadas. A substituição interna é condicional aos bytes esperados, com temporário exclusivo, sync, rechecagem antes de rename e sync de diretório; idempotência quando o estado desejado já está presente. Não é CAS atômico contra processos externos, não restaura ownership/ACL/xattrs nem escreve backup legado. Ausência/criação/exclusão não são suportadas pelo writer. O executor ainda deve coordenar checkpoints, verificar arquivos físicos e invalidar tokens de edição manual após restauração de revisão antiga. Nenhum comando chama o writer.


### Persistência nativa de regras de organização

O módulo organization_rules_store é responsável pelo envelope v1 em 99 - Catálogo/Acervo_Regras_Organizacao.json (64 KiB). O arquivo nativo prevalece sobre a configuração legada do webview; ausência permite fallback, corrupção é erro e não autoriza sobrescrita. A migração ocorre apenas no salvamento explícito e conserva a origem legada. A revisão SHA-256 dos bytes é uma precondição de gravação sob a reserva da biblioteca; a persistência reutiliza o helper de índices. Não oferece CAS entre processos ou garantia de sync de diretório. A prévia estrutural carrega a autoridade nativa sob reserva, independentemente do fallback enviado pelo frontend. O journal pode capturar, remapear e comparar/restaurar internamente o recurso Rules, preservando critérios e estados desativados, mas ainda não expõe execução estrutural. Antes de aplicar propostas, o executor deve exigir migração de regras legadas relevantes e validar todas as precondições novamente.


### Adaptador lógico da fila de downloads

downloads/recovery_adapter.rs captura imagens canônicas por raiz dos destinos e vínculos de aquisições ainda relevantes, com hash de identidade; não copia o registro global nem URLs em claro para o journal. O plano reaproveita os bloqueios da prévia. A substituição interna exige par de imagens compatível, comparação com estado esperado e equivalência integral do modelo persistido com a fila em memória; persiste uma cópia sob mutex da fila antes de publicar o novo estado em memória. Só destinos de registros vinculados e quiescentes podem mudar; histórico e outras raízes não são reescritos logicamente. O journal exige acesso ao DownloadManager para preparar e classificar Resource::Downloads. O comando de inspeção não aplica mudanças. Este adapter não é lease de toda a execução, não impede concorrência externa ou transições após liberar o mutex, não oferece CAS entre processos, e reutiliza writer sem garantia de sync de diretório. Reabertura da aplicação pode mudar estado volátil; divergência é bloqueio, não autorização de replay. Antes de expor execução, coordenar todas as transições relevantes e persistência da fila com journal pendente, inclusive auto-import e recuperação pós-reinício.


### Colisões físicas projetadas de aquisição

A prévia de downloads inclui physicalConflicts: para cada nome planejado de aquisição vinculada, resolve os componentes do destino proposto em relação à estrutura atual, pela projeção inversa dos movimentos e pelo conjunto de novas pastas. Arquivo, diretório no lugar do arquivo, symlink ou ancestral não diretório são relatados. A cadeia de origem é verificada quando a projeção inversa muda os ancestrais. Não é necessário inventariar toda a biblioteca. Colisões preexistentes sem relação com a proposta não são introduzidas como bloqueios; histórico e raízes alheias ficam fora. O resultado entra na revisão composta da prévia e é compartilhado com o planejador de imagens da fila. Trata o nome planejado atual, não sufixos alternativos, e não garante equivalência por caixa/Unicode nem proteção contra mudanças externas concorrentes. Nenhuma autorização de escrita é concedida.


### Coordenação em memória da fila

O DownloadManager compartilha um Gate entre clones. Activity é uma permissão RAII de atividade comum (múltiplas atividades são possíveis); QueueLease é exclusivo e só pode ser adquirido sem atividades, com todos os registros em estados quiescentes e sem intenção de importação pendente. Por compartilhar um registro persistido global, o escopo inicial da reserva é global e conservador. Gate não mantém mutex adquirido durante await ou I/O; atividades falham imediatamente se reservado, sem cancelamento automático. Todos os comandos de mutação e agendamento entram pelo gate; o agendador transmite uma Activity a cada worker antes de liberar sua própria, e o worker a mantém até finalizar a persistência e tentativa de auto-import, não apenas até publicar status ready. Listagem e inspeção somente leitura não exigem lease. O adaptador de imagens expõe plan/replace pelo QueueLease, e a preparação de Resource::Downloads exige o lease. O futuro executor deve manter a reserva de biblioteca junto com ele durante todos os checkpoints. Ainda não há fence persistente, descoberta de recuperação no startup da fila, vínculo de lifetime/raiz entre reservas ou exclusão entre processos. Nenhuma execução estrutural foi habilitada.


### Fence durável da fila

downloads/fence.rs mantém marcador versionado e checksummed ao lado do registro global, identificado por raiz e revisão de plano. Publica sem sobrescrita com sync de arquivo/diretório antes de preparar journal. Gate.fenced é independente da reserva RAII e impede atividade comum mesmo depois de Drop. A restauração do manager não reconcilia estados/estágios nem regrava o registro quando o marcador existe ou não pode ser validado. O acesso interno de recuperação exige reserva adequada e journal compatível; a reescrita de destinos exige imagens exatas do passo inFlight na direção correta. A liberação exige journal terminal e evidência correspondente da fila, quando há etapa Downloads, além de sincronização dos diretórios. Ausência de journal, corrupção ou raiz indisponível não autorizam liberação. Ainda não há IPC para armar/retomar/liberar, procedimento de abortar preparação, identidade física forte de raiz, vínculo de lifetime entre reservas, reconciliação de staged files após liberação ou proteção contra outros processos. Nenhuma aplicação estrutural habilitada.


### Reconciliação de checkpoints de referência

O journal reabre blobs por descritores validados, verifica tamanho e hash a cada leitura e distingue ausência de bytes vazios. reconcile_reference exige reserva de recuperação e lease com fence correspondente. Para referências JSON existentes e fila, sincroniza o recurso e seu diretório, compara exatamente as duas imagens persistidas e revalida a cadeia do journal antes de publicar o checkpoint derivado. Before/After são interpretados conforme aplicação ou compensação; divergência não produz checkpoint. Sem inFlight é idempotente. Não modifica os recursos, não cria etapas nem finaliza o journal. SQLite (durabilidade WAL), passos físicos, imagens ausentes e indistinguíveis são deliberadamente excluídos. A capacidade é interna, sem IPC de escrita; não elimina TOCTOU externo nem substitui as futuras pós-condições do executor.


### Identidade da raiz e cancelamento de preparação

Fence v2 vincula caminho canônico e revisão à identidade física de diretório (device, inode e birth time) no checksum. Revalida essa identidade antes de retomar, reescrever ou liberar. Sem birth time verificável ou com raiz substituída, falha fechada. A capacidade interna abort_preparation exige as reservas de recuperação/fila e journal íntegro contendo apenas Prepared ou Prepared + BeginRollback. Confere todas referências anteriores, revalida a cadeia e publica checkpoints de rollback sem executar operações físicas; o fence continua armado até finish verificar o estado terminal. Qualquer BeginStep, corrupção ou ausência de journal impede esse procedimento. Não é prova contra concorrência externa ou exclusão maliciosa de checkpoints, não resolve fences órfãos nem expõe escrita por IPC.


### Diagnóstico estrutural somente leitura

O IPC inspect_structural_status consulta o gate da fila, o fence e o journal, preferindo a raiz persistida no fence à seleção atual. Distingue preparação incompleta (sem registro inicial e apenas entradas de preparação), cadeia inválida, raiz indisponível ou com identidade divergente, revisão incompatível, operação preparada, pendente e terminal. O frontend exibe o diagnóstico no menu Gerenciar e na central Downloads, sem exigir biblioteca aberta. A consulta é observacional, não concede capacidades de recuperação, não modifica recursos e não garante consistência durante concorrência externa. A interface não permite liberar o marcador ou executar o cancelamento.


### Movimentação física verificada e arquivamento

O módulo library_journal/physical.rs constrói MoveProof de pais existentes e digest limitado de subárvore (identidade, metadados selecionados e conteúdo). A execução interna exige fence e etapa inFlight com prova, compara estado físico anterior/posterior, faz rename sem substituição e sincroniza os pais antes de registrar checkpoint. A compensação usa o mesmo contrato na direção inversa; uma renomeação já realizada pode ser reconhecida. Provas antigas não autorizam execução. Não é snapshot atômico nem proteção contra concorrência externa, e não integra outras referências ou criação de pastas. archive_terminal move um journal terminal completo para histórico identificado pelo checksum final, com reserva exclusiva e fence ausente, sem sobrescrita, preservando checkpoints e blobs. Não oferece ainda listagem, retenção ou undo; checksum repetido impede sobrescrita. Nenhuma execução estrutural exposta.
