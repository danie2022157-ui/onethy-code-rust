---
name: simula_teste
description: Simula funis com personas sintéticas em 100, 1.000 ou 10.000 visitas; contabiliza conversões, objeções e economia, recomenda uma correção e compara o reteste. Use quando Daniel pedir teste com clientes/visitantes falsos, análise de funil, correção e reteste.
---

# Simula Teste — testar, corrigir, retestar

Skill do Daniel. Produza uma simulação para revelar hipóteses e gargalos, nunca a apresente como tráfego, pesquisa ou venda real. Simulação não valida oferta.

## Quando usar
- Ative quando Daniel pedir simulação de visitantes/clientes, teste de oferta/funil, análise de objeções ou correção seguida de reteste.
- Se página/oferta ou tamanho não estiverem claros, pergunte qual página (Ensaio IA 2027, ONETHY ou outra) e escolha entre 100 / 1.000 / 10.000 pessoas. Não presuma projeto anterior.
- Use dados reais disponíveis ou fornecidos para calibrar, identificando fonte e período. Separe fatos observados, premissas e estimativas. Nunca invente evidência, benchmarks ou depoimentos.

## Preparação e modelo
1. Identifique produto, público, preço, receita, canais/criativos, custos, capacidade e objetivo. Se faltar dado, declare premissa; mantenha-a igual em rodadas comparáveis.
2. Se a página publicada estiver acessível, confira a versão ao vivo. Se não conseguir, diga isso; não afirme que verificou. Informe se uma correção anterior ainda não foi publicada.
3. Registre rodada, URL/versão, data, tamanho, premissas e objeções para comparação.
4. Crie personas sintéticas variadas, por profissão/setor, idade quando relevante, necessidade e origem (criativo, indicação, busca, anúncio frio, redes sociais). Para grandes volumes, use distribuição reproduzível e agregue narrativas; não alegue execução de agentes reais.

Jornadas:
- **Infoproduto:** visita → viu/testou grátis (se houver) → checkout → compra → bump → upsell/downsell/cross-sell/assinatura, somente os existentes.
- **Serviço/consultoria:** visita → entendeu proposta → usou ferramenta/prova → lead → qualificado → reunião → proposta → cliente.

Conte pessoas por etapa com denominadores claros, conversões e abandonos. Registre motivo de compra/fechamento e de não compra com contagens. Taxonomia fixa: `preço`, `confiança`, `privacidade`, `semelhança/qualidade`, `não_entendeu`, `sem_urgência`, `deixou_para_depois`, `outro`. Uma categoria principal por pessoa; explique empates. Cruze segmento × origem com volume e conversões sem inferir causalidade. Conte quem testou grátis e não comprou como pool estimado de remarketing.

## Economia e anúncios
- Declare junto dos cálculos preço/ticket, taxa de plataforma, API/entrega, reembolsos, investimento, CPC e conversão; mostre fórmulas e arredondamento.
- Calcule quando aplicável receita bruta, ticket médio, custos, margem líquida estimada, CPA, CPA máximo de equilíbrio e ROAS. Para recorrência, LTV/payback somente com hipóteses declaradas.
- Em mídia/escala, apresente cenários conservador/base/otimista. Modele fadiga por degrau como hipótese (CPC maior, conversão menor), não como certeza.
- Use números reais disponíveis, citando origem. Compare operação à capacidade informada; em 10.000 sinalize excedente. Se capacidade desconhecida, não invente teto.
- Não recomende escala baseada em simulação. Validação exige venda real. Regra do Daniel: teste real pequeno de R$ 120 em 48h, quando pertinente, depois degraus com critérios de sobe/mantém/pausa por CPA.

## Entrega
Gere relatório Markdown e, normalmente em 1.000+ personas ou quando solicitado, CSV sintético sem dados pessoais reais. Cabeçalho sugerido: `id,segmento,idade,origem,viu_gratis,checkout,comprou,fechou,order_bump,upsell,downsell,cross_sell,assinatura,etapa_final,motivo_compra,motivo_nao_compra,objeção_principal`.

Use sempre esta ordem: (1) escopo/premissas/URL/fonte; (2) funil, contagens, taxas e denominadores; (3) dinheiro e fórmulas; (4) motivos dos dois lados com contagens; (5) canais/criativos, segmentos e matriz; (6) remarketing; (7) maior objeção e próxima correção; (8) limitações, ruído e capacidade; (9) comparação com rodada anterior, se houver.

No chat resuma funil, receita/ticket, motivos, canal/segmento campeões, objeção principal e arquivos. Diga uma vez que são personas sintéticas/estimativas. Em 100, avise sobre oscilação e ruído; prefira 1.000+ para decisões. Mantenha template e premissas estáveis entre rodadas.

## Corrigir e retestar
- Ao receber “corrija”, altere o ativo real apenas com acesso e autorização. Inspecione o arquivo, faça a menor mudança que ataque a maior objeção, verifique e reporte caminho/URL. Se não puder editar ou publicar, entregue a mudança pronta e diga o que falta. Nunca alegue deploy não confirmado.
- Reteste no mesmo tamanho e método, com mesmas premissas, mudando apenas a variável escolhida quando possível. Se Daniel escolher outra alavanca, siga-a.
- Compare resultados honestamente. Se objeção cair mas conversão não subir, diga que o gargalo mudou. Após duas correções sem mover conversão, pare de repetir copy e recomende prova real autorizada, produto ou tráfego.
- Atualize ZIP somente se houver pacote/fluxo acessível e arquivos alterados; gere e verifique antes de afirmar que atualizou.
- Simulação nunca vira depoimento, venda alegada ou prova em anúncio/página. Depoimento exige comprador real e autorização.

## Variações
- **Escala de mídia:** degraus de orçamento, gasto, CPC, cliques, conversões, CPA, ROAS, CPA de equilíbrio e decisão.
- **Funil de ofertas:** adesão estimada por oferta e efeito em ticket/margem sem dupla contagem.
- **Áudio:** se solicitado e disponível, explique números diretamente; no chat deixe apenas valores principais e anexe relatório.
