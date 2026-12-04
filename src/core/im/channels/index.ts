import { registerChannelFactory } from '../channelRegistry'
import { QQChannelAdapter } from './qq/QQChannelAdapter'
import { WeChatChannelAdapter } from './wechat/WeChatChannelAdapter'

/**
 * 渠道工厂注册中心 —— 新增 IM 平台只需三步：
 * 1. channels/<platform>/ 下实现 adapter（boot 自装配配置；需要扫码/授权登录则实现 login/pollLogin）
 * 2. 此处追加一行工厂注册
 * 3. 设置页（ImSettings.vue）添加该平台的配置 UI
 * 配置键约定：im.<channel>.enabled / im.<channel>.*（owner 绑定默认 im.<channel>.ownerId）
 */
registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => new QQChannelAdapter() })
registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => new WeChatChannelAdapter() })
