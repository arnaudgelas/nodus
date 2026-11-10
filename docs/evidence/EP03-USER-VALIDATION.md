# EP-03 external-user validation protocol

**Status:** protocol ready; recruitment and interviews not yet performed.

This protocol is the reproducible evidence package for EP-03. It does not count
maintainers, agents, synthetic personas, or development preferences as external
validation.

## Acceptance rule

Recruit at least five independent practitioners who work with real graph,
hypergraph, network-science, or knowledge-graph data. Record all outcomes,
including rejection and lack of value. The original product gate passes only if
at least three identify material value they cannot obtain from their current
tools.

Participants must approve the level at which their input may be retained:

- public and attributable;
- public and anonymized;
- private summary only; or
- no retention, in which case the interview cannot be evidence.

Do not collect proprietary datasets. Prefer participant-provided schemas,
cardinality ranges, redacted examples, and generated reproductions.

## Reproducible demonstration

Use a clean source checkout at the revision named in the interview record. Run
the README Python example with `GRAPHBLAS_OPENMP=off`, then show:

1. a structural relation and a role-typed hyperedge;
2. role intersection and cross-role expansion;
3. a bounded WALK query and an analytics call;
4. batched mutation; and
5. checkpoint save/load, clearly labeled experimental durability.

Record setup time, every workaround, and whether the example maps to the
participant's actual problem. Do not substitute a product pitch for workload
capture.

## Interview script

1. What decision or operation does the workload support today?
2. Which entities, binary edges, hyperedges, and roles exist?
3. Which queries are frequent, expensive, or currently impossible?
4. Are path results endpoints, paths, counts, or ranked values?
5. Which property types, null behavior, and schema rules are required?
6. How many vertices, edges, hyperedges, roles, and properties are typical and
   maximal?
7. What are the mutation rate, batch size, burst shape, and delete fraction?
8. How many readers and writers run concurrently?
9. What latency, throughput, memory, startup, and checkpoint limits matter?
10. What durability, recovery-point, and recovery-time guarantees are required?
11. What tool is used now, and what exact limitation motivates a change?
12. Would Nodus's role model remove a workaround? If not, why not?
13. Which interface and deployment target are required?
14. What evidence would justify a prototype, migration, or rejection?

## Workload capture template

Create one record per participant with these fields:

| Field | Required content |
|---|---|
| Evidence ID | `U01` through `U05` or later |
| Consent | Retention level and date |
| Practitioner | Role, domain, and independence from Nodus |
| Current tool | Product/library and workaround |
| Data model | Entity, relation, hyperedge, role, and property examples |
| Scale | Typical and maximum cardinalities |
| Query mix | Named shapes, weights, path semantics, and analytics |
| Mutations | Rate, batch distribution, deletes, and schema changes |
| Concurrency | Reader/writer counts and snapshot needs |
| Durability | Recovery and checkpoint requirements |
| Targets | Latency, throughput, memory, startup, and artifact platform |
| Unmet value | Exact capability unavailable today, or `none` |
| Reproduction | Redacted fixture/generator and commands, if permitted |
| Outcome | Proceed, change scope, defer, or reject, with reason |

## Scoring rubric

Score each dimension from 0 to 2. Scores rank needs; they do not replace the
three-of-five qualitative gate.

- **Role-model fit:** 0 for no role need; 1 when roles are useful but
  replaceable; 2 when they remove a material workaround.
- **Query fit:** 0 for an unsupported core query; 1 for partial fit; 2 when the
  core query is reproducible.
- **Mutation fit:** 0 for incompatible; 1 for adaptable; 2 when batching and
  rate match.
- **Operational fit:** 0 when a hard requirement is missing; 1 when a prototype
  is acceptable; 2 when preview constraints are acceptable.
- **Unmet value:** 0 for none; 1 for convenience; 2 for a material capability
  unavailable in the current tool.
- **Adoption intent:** 0 for none; 1 for willingness to evaluate; 2 for
  willingness to run the participant's workload.

## Evidence register

| ID | Consent | Interviewed | Reproduction | Unmet value | Outcome |
|---|---|---|---|---|---|
| U01 | Pending | No | None | Unknown | Pending |
| U02 | Pending | No | None | Unknown | Pending |
| U03 | Pending | No | None | Unknown | Pending |
| U04 | Pending | No | None | Unknown | Pending |
| U05 | Pending | No | None | Unknown | Pending |

## Validation and decision output

A maintainer must verify that each counted participant is external, consent is
recorded, claims trace to notes, and reproductions contain no restricted data.
The final report must publish the numerator and denominator, negative outcomes,
ranked needs, workload weights for EP-04, and any proposed scope change. Until
then EP-03 remains externally blocked at zero of five completed interviews.
