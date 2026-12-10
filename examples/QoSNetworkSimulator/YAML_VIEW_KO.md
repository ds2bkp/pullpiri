<!--
SPDX-FileCopyrightText: Copyright 2026 LG Electronics Inc.
SPDX-License-Identifier: Apache-2.0
-->

# Web 전송 YAML 조회

[English](YAML_VIEW.md)

- Overview에서 **API Server** 선택 후 **Internal**을 열면 오른쪽에 전송한 YAML 이름 버튼이 표시됩니다.
- 버튼을 누르면 별도 팝업 대화상자에 YAML을 표시합니다. 닫기 버튼 또는 Esc로 닫습니다. `launch`/`terminate`, 전송 시각, `sending`/`accepted`/`failed`를 구분합니다.
- 원문의 QoS 관련 필드는 색상으로 강조하며 저장/전송 내용을 변경하지 않습니다. 현재 Model QoS 요구사항은 QoS 비교군의 차량 쪽 Model(Download는 수신, Upload는 송신)의 Network 문서 `spec.wanQoS`에 들어갑니다. 공통 수신 요구 대역폭 annotation 자체는 QoS 적용을 뜻하지 않습니다.
- `accepted`는 API 접수 결과이며 실제 Pod Ready나 Pullpiri 내부 저장 내용의 검증이 아닙니다.
- **Refresh YAML list**로 새 전송 기록을 조회합니다. 자동 계측 업데이트는 열어 둔 원문을 덮어쓰지 않습니다.
- 저장 위치는 `PULLPIRI_RECEIVER_DIR/yaml-submissions.json`이며 기본값은 `/run/pullpiri/network/yaml-submissions.json`입니다. 최근 100건을 유지하며 Reset 성공 시 목록·팝업을 비웁니다. SimulatorControl은 Reset 시 저장 파일도 비웁니다. Web의 삭제 기준은 재시작 후에도 유지됩니다. `/run` 기본 경로는 OS 재부팅 시 삭제될 수 있습니다.
- 기본 Model 유형은 `EmergncyLocation`, `VideoPhone`, `VideoStream`, `ADMapDownload` 4가지 Model 유형입니다. 4가지 Model 유형을 모두 Deploy하면 QoS 비교군의 Model 4개가 각각 **Model 배포 요청** 하나씩, 모두 4개의 요청을 Pullpiri로 보냅니다. 각 요청은 Scenario/Network/Package/Model 네 문서의 묶음이며, 문서 수는 Model 유형 수와 관계가 없습니다.
- 외부 Simulator Pod 3개(무선 1개, DDS Publisher·Receiver 2개)와 나머지 송수신 워커 12개는 예제 관리자가 직접 만들기 때문에 **총 워커는 19개**이지만 API Server로 가는 배포 요청은 4개입니다. Simulator의 manifest 재구성 YAML은 실제 API 전송 원문이 아닙니다. Deploy를 일부 해제하면 선택한 Model 유형 수에 따라 요청 수도 줄어듭니다.
- Original 워커와 직접 만드는 워커에는 `wanQoS`를 넣지 않습니다. QoS용 Policy 문서나 Package policy 참조도 만들지 않습니다. 제어할 WAN은 `kind: Network`(`networkType: wan`) 문서로 정하며, 별도 설정 파일은 쓰지 않습니다.
- 전송 원문 기록이 없으면 manifest에서 YAML을 재구성해 별도 표시합니다. 이는 원문/접수 결과/전송 시각을 복원한 것이 아니며 이미 정리된 모델은 manifest에 없을 수 있습니다.
- 원문 전체를 저장하므로 이 인증 없는 개발용 Web은 신뢰된 환경에서만 사용해야 합니다.
- 실제 kernel 검증 결과와 RX 계측을 표시합니다.
- YAML 조회는 Web 및 외부 SimulatorControl에서 제공하며 Pullpiri 제품 소스나 서비스 변경을 요구하지 않습니다.
