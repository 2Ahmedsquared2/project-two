# Summary (lead_ms_vs_recv; + = node first; n = blocks with a matching public-WS trade)

## Pooled by setup x instance

|setup|instance_type|runs_ok|runs_failed|failed_runs|blocks|all_n|all_node_first_pct|all_p10|all_p50|all_p90|all_p99|BTC_n|BTC_node_first_pct|BTC_p10|BTC_p50|BTC_p90|BTC_p99|
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
|batched/off|m8a.4xlarge|1|0||8402|3591|1.8|-634.6|-258.1|-84.4|31.5|696|1.9|-645.3|-263.6|-76.2|23.0|
|batched/on|m8a.4xlarge|1|0||8451|3446|2.6|-646.0|-267.1|-77.1|81.2|733|3.3|-705.7|-295.1|-52.5|37.8|
|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|7|0||54132|26139|5.4|-482.6|-196.5|-34.0|129.7|5361|7.9|-467.9|-179.5|-11.8|121.2|
|n/a/unstamped(off)|m8a.4xlarge|0|3|run21_G,run22_G,run23_G|0|0||||||0||||||
|n/a/unstamped(off)|m8i.4xlarge (assumed, not stamped)|0|4|run02_E,run04_D,run05_A,run10_E|0|0||||||0||||||
|streaming/off|m8a.4xlarge|1|0||4390|3093|33.7|-41.0|-20.5|43.4|217.6|583|46.1|-32.9|-6.4|55.0|189.7|
|streaming/on|m8a.4xlarge|1|0||4355|2814|23.2|-48.9|-33.8|29.0|178.7|434|47.5|-46.1|-2.7|55.5|199.6|
|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|7|0||42784|27975|27.8|-61.1|-27.9|45.2|213.4|5657|40.3|-93.9|-12.1|59.4|225.2|

## Per run (failed runs included)

|run|setup|instance_type|failed|fail_reason|blocks|all_n|all_node_first_pct|all_p10|all_p50|all_p90|all_p99|all_p50_vs_node_write|BTC_n|BTC_p50|btc_method|
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
|run01_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||5803|3947.0|19.9|-114.6|-34.9|21.9|187.3||870.0|-31.6|APPROX: block lead joined on height (coins file has no lead)|
|run02_E|n/a/unstamped(off)|m8i.4xlarge (assumed, not stamped)|True|not live on pin3 (206.223.226.137 only) after 480 s|0|||||||||||
|run03_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||3442|1886.0|5.8|-490.3|-198.5|-34.3|195.0|-15.2|261.0|-186.4|APPROX: block lead joined on height (coins file has no lead)|
|run04_D|n/a/unstamped(off)|m8i.4xlarge (assumed, not stamped)|True|not live on default peers after 720 s|0|||||||||||
|run05_A|n/a/unstamped(off)|m8i.4xlarge (assumed, not stamped)|True|not live on default peers after 720 s|0|||||||||||
|run06_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||6172|4066.0|23.1|-50.7|-32.2|30.0|195.7||685.0|-22.7|APPROX: block lead joined on height (coins file has no lead)|
|run07_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8492|4509.0|3.3|-462.0|-201.9|-45.4|89.2|-32.9|1110.0|-200.6|APPROX: block lead joined on height (coins file has no lead)|
|run08_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||6456|4212.0|23.6|-137.8|-32.5|30.8|200.9||764.0|-27.4|APPROX: block lead joined on height (coins file has no lead)|
|run09_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8423|3534.0|2.9|-454.7|-200.4|-59.2|57.1|-26.0|602.0|-177.6|APPROX: block lead joined on height (coins file has no lead)|
|run10_E|n/a/unstamped(off)|m8i.4xlarge (assumed, not stamped)|True|not live on pin3 (206.223.226.137 only) after 300 s|0|||||||||||
|run11_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||6071|3446.0|20.2|-50.8|-33.9|21.5|171.3||529.0|-18.5|APPROX: block lead joined on height (coins file has no lead)|
|run12_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8481|3878.0|3.8|-490.7|-212.3|-56.8|91.3|-17.9|697.0|-202.7|coin-level lead (coins file)|
|run13_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||5780|3716.0|26.4|-44.5|-26.5|29.8|198.5||718.0|-21.5|coin-level lead (coins file)|
|run14_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8491|4504.0|6.9|-512.8|-185.3|-18.2|146.5|-6.5|1170.0|-170.6|coin-level lead (coins file)|
|run15_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||6287|4099.0|24.2|-53.6|-34.5|34.0|199.2||837.0|-27.4|coin-level lead (coins file)|
|run16_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8461|3958.0|10.8|-428.0|-155.7|5.6|198.7|0.6|841.0|-131.4|coin-level lead (coins file)|
|run17_C|streaming/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||6215|4489.0|53.5|-58.2|3.2|87.3|305.9||1254.0|11.3|coin-level lead (coins file)|
|run18_B|batched/unstamped(off)|m8i.4xlarge (assumed, not stamped)|False||8342|3870.0|4.5|-537.5|-227.1|-48.2|115.7|-15.0|680.0|-209.6|coin-level lead (coins file)|
|run19_C|streaming/off|m8a.4xlarge|False||4390|3093.0|33.7|-41.0|-20.5|43.4|217.6||583.0|-6.4|coin-level lead (coins file)|
|run20_F|streaming/on|m8a.4xlarge|False||4355|2814.0|23.2|-48.9|-33.8|29.0|178.7||434.0|-2.7|coin-level lead (coins file)|
|run21_G|n/a/unstamped(off)|m8a.4xlarge|True|no G candidate went live (tried 3, last 13.158.36.100)|0|||||||||||
|run22_G|n/a/unstamped(off)|m8a.4xlarge|True|no G candidate went live (tried 3, last 31.223.196.172)|0|||||||||||
|run23_G|n/a/unstamped(off)|m8a.4xlarge|True|no G candidate went live (tried 0, last 31.223.196.172)|0|||||||||||
|run25_B|batched/off|m8a.4xlarge|False||8402|3591.0|1.8|-634.6|-258.1|-84.4|31.5|-26.2|696.0|-263.6|coin-level lead (coins file)|
|run26_H|batched/on|m8a.4xlarge|False||8451|3446.0|2.6|-646.0|-267.1|-77.1|81.2|-20.7|733.0|-295.1|coin-level lead (coins file)|

## Lead vs apply rate (per minute, within capture window)

|run|minutes|corr_lead_vs_apply10|corr_lead_vs_apply_over_chain|corr_lead_vs_feed_age|median_chain_bps|median_apply_bps_2m|
|---|---|---|---|---|---|---|
|run09_B|9|-0.5|0.5|-0.3|14.0|14.0|
|run11_C|10|-0.6|0.2|-0.1|14.1|14.1|
|run12_B|10|-0.6|-0.7|0.7|14.1|14.1|
|run13_C|10|-0.5|-0.2|0.3|14.1|14.1|
|run14_B|10|-0.2|0.8|-1.0|14.2|14.2|
|run15_C|10|0.4|0.5|-0.6|14.2|14.2|
|run16_B|10|-0.6|0.1|-0.1|14.0|14.0|
|run17_C|10|-0.3|0.8|-0.9|14.0|14.0|
|run18_B|10|-0.7|-0.3|0.3|13.9|13.9|
|run19_C|8|-0.3|0.6|-0.2|14.1|14.1|
|run20_F|8|0.4|0.1|-0.0|13.7|13.7|
|run25_B|10|0.7|-0.3|0.3|14.1|14.1|
|run26_H|10|-0.1|0.4|-0.6|14.1|14.1|
