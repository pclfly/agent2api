import { t } from '../i18n'

export const CUSTOM_BALANCE_SCHEMES = {
  openrouter: {
    label: 'OpenRouter',
    endpoint: '{base}/key + {base}/credits（Management Key）',
    note: t('默认用这条账号的 API Key 查询当前 Key 的限额（/key）；账户级余额（也就是控制台看到的剩余金额）需要另外填 OpenRouter 的 Management Key —— 它不是转发用的 API Key，要在 OpenRouter 控制台的 Settings → Management Keys 里单独创建。填了之后才会查 /credits，并与 Key 限额取较小值。没填时余额列显示「账户余额需 Management Key」：因为账户级余额这个接口不认普通 Key，而 Key 本身没设限额时也没有别的可读数字。免费层账号余额为 0 仍可使用免费模型，不要给这类账号配置余额限制器。'),
    fields: [
      {
        key: 'accessToken' as const,
        label: t('OpenRouter Management Key（可选）'),
        secret: true,
        placeholder: t('Settings → Management Keys 生成的密钥'),
        hint: t('可选；只用于读取账户余额。留空 = 不修改，清除用右边的按钮'),
      },
    ],
  },
  new_api_key: {
    label: 'NewAPI Key 额度',
    endpoint: '{base}/api/usage/token',
    note: t('用这条账号的 API Key 查询 Key 的剩余配额（NewAPI / OneAPI 的 Key 用量接口），不需要额外配置；按 500000 配额 = 1 USD 换算。'),
    fields: [],
  },
  auto: {
    label: t('自动检测'),
    endpoint: t('自动探测 Sub2API / NewAPI Key 用量接口'),
    note: t('用这条账号的 API Key 自动探测常见中转站的余额接口（Sub2API 与 NewAPI Key 用量）；命中后自动缓存并复用，不需要额外配置。'),
    fields: [],
  },
}
