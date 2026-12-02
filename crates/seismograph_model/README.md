<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Seismograph Model Logo" width="96">

# Seismograph Model

[![crate.io](https://img.shields.io/crates/v/seismograph_model.svg)](https://crates.io/crates/seismograph_model)
[![docs.rs](https://docs.rs/seismograph_model/badge.svg)](https://docs.rs/seismograph_model)
[![MSRV](https://img.shields.io/crates/msrv/seismograph_model)](https://crates.io/crates/seismograph_model)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Immutable in-memory models for one Seismograph snapshot.

[`Model::from_snapshot`][__link0] consumes decoded snapshot data and stores each
source event once. The constructor interns ordered stacks, builds thread
membership, allocation lifetimes, primitive groups, I/O operations, cache
tiers, thread relationships, and chronological indexes in one source-event
pass. It also decodes each known runtime and allocator source once.
A [`Model`][__link1] can represent the complete snapshot or a filtered logical
selection. Each model exposes read-only domain data with eager summaries.
Filtered models keep the original capture sources and immutable event
storage. Their event collections and event-derived domains contain only the
selected evidence.
Event access uses normalized [`std::time::Instant`][__link2] values. The
[`Capture::instant_anchor`][__link3] value is the first retained event instant.
The [`runtime`][__link4] module owns runtime lifecycle reconstruction. The
`seismograph_runtime` crate only records and decodes producer data.

Model enums expose `caption()` methods with predefined display text.
Producer enums use the checked [`EnumExt::caption`][__link5] method.
The [`hotspot`][__link6] module analyzes retained evidence. Its [`hotspot::Config`][__link7]
supports Serde and Jiff duration strings for saved analyzer configuration.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/seismograph_model">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQb2Sxuc0kOamQbNqjVUn4VJq0bsnFE8t5tHMEbV2WMSrlegAVhZIGCcXNlaXNtb2dyYXBoX21vZGVsZTAuMS4w
 [__link0]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/?search=Model::from_snapshot
 [__link1]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/struct.Model.html
 [__link2]: https://doc.rust-lang.org/stable/std/?search=time::Instant
 [__link3]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/?search=Capture::instant_anchor
 [__link4]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/runtime/index.html
 [__link5]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/?search=EnumExt::caption
 [__link6]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/hotspot/index.html
 [__link7]: https://docs.rs/seismograph_model/0.1.0/seismograph_model/?search=hotspot::Config
