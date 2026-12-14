# 제품

- 제품명: **딸각 포토 에디터 (Ttalgak Photo Editor)**
- 기반: PhotoCraft (storytold/photocraft) MIT/Apache-2.0 포크
- AI 패널 양식 참고: PhotoCraft R10 (bjjmusic/photocraft-r10) — 라이선스 고지 포함
- 생성 백엔드: ComfyUI 없음. 로컬 Muse 브리지(포트 8188) → 사용자 본인의 Muse
- 계획 문서: ~/workspace/muse-bridge/FORK-PLAN.md

## 핵심 UX: 비동기 작업 큐 (2026-12-14 사용자 확정)

- 사용자는 영역을 클릭해 지목하고 지시를 입력하면 작업이 큐에 들어가고, 완료를 기다리지 않고 바로 다음 영역/사진으로 넘어간다.
- R10의 모달 AI Fill 다이얼로그(완료까지 막힘)와 반대 방향. 지시 입력은 가볍게, 실행은 백그라운드.
- 작업 패널에서 대기/실행 중/완료/실패 상태를 보고, 완료된 결과는 새 레이어로 얹힌다.
- 실패하거나 마음에 안 드는 작업은 지시를 고쳐 다시 큐에 넣을 수 있다.
- 백엔드는 Muse 단독, ComfyUI 단독, Muse가 감독하고 ComfyUI가 생성하는 조합을 지원한다. 야간 배치(맡겨놓고 자기)가 핵심 사용 흐름.
